//! External merge sort for exact byte keys. A level holds at most one
//! private, unlinked run. Merging two runs requires only their current keys.
use std::{
    collections::BTreeSet,
    fs::File,
    io::{self, BufRead, BufReader, BufWriter, Read, Seek, Write},
};

#[derive(Default)]
pub(in crate::backup) struct Distinct {
    batch: BTreeSet<Vec<u8>>,
    bytes: usize,
    count: usize,
    levels: Vec<Option<File>>,
}

fn append(out: &mut BufWriter<File>, key: &[u8]) -> io::Result<()> {
    out.write_all(&key.len().to_le_bytes())?;
    out.write_all(key)
}

fn keys(file: File) -> impl Iterator<Item = io::Result<Vec<u8>>> {
    let mut reader = BufReader::new(file);
    std::iter::from_fn(move || {
        if matches!(reader.fill_buf(), Ok([])) {
            return None;
        }
        let mut len = [0; size_of::<usize>()];
        Some(reader.read_exact(&mut len).and_then(|_| {
            let mut key = vec![0; usize::from_le_bytes(len)];
            reader.read_exact(&mut key)?;
            Ok(key)
        }))
    })
}

fn merge(left: File, right: File) -> io::Result<File> {
    let mut out = BufWriter::new(tempfile::tempfile()?);
    let mut left = keys(left);
    let mut right = keys(right);
    let mut a = left.next().transpose()?;
    let mut b = right.next().transpose()?;
    while let (Some(x), Some(y)) = (&a, &b) {
        append(&mut out, x.min(y))?;
        let order = x.cmp(y);
        if order.is_le() {
            a = left.next().transpose()?;
        }
        if order.is_ge() {
            b = right.next().transpose()?;
        }
    }
    if let Some(last) = a.or(b) {
        append(&mut out, &last)?;
    }
    for key in left.chain(right) {
        append(&mut out, &key?)?;
    }
    out.rewind()?;
    Ok(out.into_inner()?)
}

impl Distinct {
    pub(in crate::backup) fn insert(&mut self, key: &[u8]) -> io::Result<()> {
        self.count += 1;
        if self.batch.insert(key.to_vec()) {
            self.bytes += key.len() + size_of::<Vec<u8>>();
            if self.bytes >= 1024 * 1024 {
                self.flush()?;
            }
        }
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.batch.is_empty() {
            return Ok(());
        }
        let mut out = BufWriter::new(tempfile::tempfile()?);
        for key in std::mem::take(&mut self.batch) {
            append(&mut out, &key)?;
        }
        self.bytes = 0;
        out.rewind()?;
        let mut run = out.into_inner()?;
        for slot in &mut self.levels {
            let Some(other) = slot.take() else {
                *slot = Some(run);
                return Ok(());
            };
            run = merge(other, run)?;
        }
        self.levels.push(Some(run));
        Ok(())
    }

    pub(in crate::backup) fn sorted(
        mut self,
    ) -> io::Result<impl Iterator<Item = io::Result<Vec<u8>>>> {
        self.flush()?;
        let mut runs = self.levels.into_iter().flatten();
        let file = match runs.next() {
            Some(first) => runs.try_fold(first, merge)?,
            None => tempfile::tempfile()?,
        };
        Ok(keys(file))
    }

    pub(in crate::backup) fn ensure_unique(self) -> io::Result<()> {
        let expected = self.count;
        let mut count = 0;
        for key in self.sorted()? {
            key?;
            count += 1;
        }
        if count != expected {
            return Err(io::Error::other("duplicate backup path"));
        }
        Ok(())
    }
}
