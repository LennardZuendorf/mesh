use super::Held;
use crate::backup::read::Cursor;
use serde::{Deserialize, Serialize, Serializer, ser::SerializeSeq};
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
    count: usize,
}

impl HeldList {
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
            rows: self
                .rows
                .map(BufWriter::into_inner)
                .transpose()?
                .map(Arc::new),
            count: self.count,
        })
    }
}
