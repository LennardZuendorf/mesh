//! Treat a reviewed file/directory collision as one no-replace installation.
//! Retain the whole displaced directory, including every reviewed inode.
use super::*;
use std::collections::{BTreeMap, BTreeSet};

pub(super) const DIRECTORY: u32 = 0o040000;

fn fingerprint(files: Vec<(Vec<u8>, Fingerprint)>) -> io::Result<Fingerprint> {
    let mut hash = Sha256::new();
    for (path, file) in &files {
        validate(path)?;
        if file.mode == DIRECTORY {
            return Err(invalid());
        }
        hash.update((path.len() as u64).to_le_bytes());
        hash.update(path);
        hash.update(file.mode.to_le_bytes());
        hash.update(file.sha256);
    }
    Ok(Fingerprint {
        mode: DIRECTORY,
        sha256: hash.finalize().into(),
        members: files.into_iter().map(|(p, _)| p).collect(),
    })
}

/// The flat, sorted edit list includes the replaced leaf and all added or
/// removed children. A sibling such as "a.md" can sort between "a" and "a/b".
pub(super) fn group(edits: Vec<Edit>) -> io::Result<Vec<Edit>> {
    let mut roots = BTreeMap::<Vec<u8>, Edit>::new();
    let mut children = BTreeMap::<Vec<u8>, Vec<(Vec<u8>, Fingerprint)>>::new();
    for edit in edits {
        let parent = edit
            .path
            .iter()
            .enumerate()
            .filter(|(_, b)| **b == b'/')
            .find_map(|(i, _)| roots.get(&edit.path[..i]));
        if let Some(parent) = parent {
            let member = match (&parent.before, &parent.after, edit.before, edit.after) {
                (Some(_), None, None, Some(after)) => after,
                (None, Some(_), Some(before), None) => before,
                _ => return Err(invalid()),
            };
            children
                .entry(parent.path.clone())
                .or_default()
                .push((edit.path[parent.path.len() + 1..].to_vec(), member));
        } else {
            roots.insert(edit.path.clone(), edit);
        }
    }
    for (key, files) in children {
        let edit = roots.get_mut(&key).ok_or_else(invalid)?;
        let dir = Some(fingerprint(files)?);
        if edit.before.is_none() {
            edit.before = dir;
        } else {
            edit.after = dir;
        }
        edit.change = "replace".into();
    }
    Ok(roots.into_values().collect())
}

impl RestorePlan {
    /// Recovery compares the flat Git diff with the grouped filesystem plan.
    pub(crate) fn includes_change(&self, path: &[u8]) -> bool {
        let lookup = |p: &[u8]| self.edits.binary_search_by(|e| e.path.as_slice().cmp(p));
        lookup(path).is_ok()
            || path.iter().enumerate().any(|(i, b)| {
                if *b != b'/' {
                    return false;
                }
                let Ok(index) = lookup(&path[..i]) else {
                    return false;
                };
                let edit = &self.edits[index];
                edit.before.iter().chain(&edit.after).any(|f| {
                    f.members
                        .binary_search_by(|p| p.as_slice().cmp(&path[i + 1..]))
                        .is_ok()
                })
            })
    }
}

/// Require an exact listing at each level before reading file contents.
/// No empty, excluded or previously unseen descendant may move with the tree.
pub(super) fn tree_identity(root: &File, members: &[Vec<u8>]) -> io::Result<EntryId> {
    let mut contents = BTreeMap::<&[u8], BTreeSet<&[u8]>>::new();
    for path in members {
        validate(path)?;
        let mut start = 0usize;
        for end in path
            .iter()
            .enumerate()
            .filter_map(|(i, b)| (*b == b'/').then_some(i))
            .chain([path.len()])
        {
            contents
                .entry(&path[..start.saturating_sub(1)])
                .or_default()
                .insert(&path[start..end]);
            start = end + 1;
        }
    }
    let mut hash = Sha256::new();
    let mut record = |(dev, ino): Identity| {
        hash.update(dev.to_le_bytes());
        hash.update(ino.to_le_bytes());
    };
    for (path, mut expected) in contents {
        let dir = if path.is_empty() {
            root.try_clone()?
        } else {
            let (base, leaf) = parent(root, path, false)?;
            directory(&base, &leaf)?
        };
        if dir.metadata()?.dev() != root.metadata()?.dev() {
            return Err(invalid());
        }
        record(identity(&dir)?);
        for child in super::super::scan::siblings(&dir)? {
            let (name, alias) = child?;
            if alias || !expected.remove(name.as_slice()) {
                return Err(invalid());
            }
        }
        if !expected.is_empty() {
            return Err(invalid());
        }
    }
    for path in members {
        let (dir, leaf) = parent(root, path, false)?;
        let Some(EntryId::Leaf(id)) = entry_id(&dir, &leaf, &None)? else {
            return Err(invalid());
        };
        record(id);
    }
    Ok(EntryId::Tree(hash.finalize().into()))
}

pub(super) fn read(root: &File, members: &[Vec<u8>]) -> io::Result<Fingerprint> {
    let pin = tree_identity(root, members)?;
    let mut files = Vec::with_capacity(members.len());
    for path in members {
        let (dir, leaf) = parent(root, path, false)?;
        let file = preimage(&dir, &leaf, &None)?.ok_or_else(invalid)?;
        files.push((path.clone(), file));
    }
    if pin != tree_identity(root, members)? {
        return Err(invalid());
    }
    fingerprint(files)
}
