use super::*;

#[tokio::test]
async fn interleaved_pages_unpack_each_review_version_once() {
    use crate::backup::scan::{ScanPolicy, scan};
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().canonicalize().unwrap();
    let db = dir.join("history");
    let history = History::new(&db);
    history.init().await.unwrap();
    let work = dir.join("work");
    std::fs::create_dir(&work).unwrap();
    let root = File::open(&work).unwrap();
    let mut versions = Vec::new();
    for index in 0..5 {
        let data = (0..1_048_593)
            .map(|i| ((i + index) % 251) as u8)
            .collect::<Vec<_>>();
        std::fs::write(work.join("file"), &data).unwrap();
        let save = history
            .capture(&root, &scan(&root, &ScanPolicy::default()).unwrap())
            .await
            .unwrap();
        versions.push((save.tree, data));
    }
    let (_, proposed) = versions.pop().unwrap();
    let blob = history
        .stage_resolution(
            File::open(work.join("file")).unwrap(),
            &Sha256::digest(&proposed)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>(),
            MAX_CACHED_BLOB,
        )
        .await
        .unwrap();
    let ranges = RangeCache::default();
    let before = EXTRACTIONS.get();
    for offset in (0..versions[0].1.len()).step_by(65536) {
        for (tree, data) in &versions {
            let history = History::new(&db).with_range_cache(ranges.clone());
            let (page, len) = history
                .review_range(tree, b"file", offset as u64)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(len, data.len() as u64);
            assert_eq!(page, &data[offset..(offset + 65536).min(data.len())]);
        }
        let history = History::new(&db).with_range_cache(ranges.clone());
        let (page, len) = history.proposal_range(&blob, offset as u64).await.unwrap();
        assert_eq!(len, proposed.len() as u64);
        assert_eq!(
            page,
            &proposed[offset..(offset + 65536).min(proposed.len())]
        );
    }
    assert_eq!(EXTRACTIONS.get() - before, versions.len() + 1);
    let history = history.with_range_cache(ranges.clone());
    File::create(work.join("file"))
        .unwrap()
        .set_len(MAX_CACHED_BLOB + 1)
        .unwrap();
    let oversized = history
        .capture(&root, &scan(&root, &ScanPolicy::default()).unwrap())
        .await
        .unwrap();
    let (tail, len) = history
        .review_range(&oversized.tree, b"file", MAX_CACHED_BLOB)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(len, MAX_CACHED_BLOB + 1);
    assert_eq!(tail, [0]);
    for (tree, _) in &versions {
        history
            .review_range(tree, b"file", 0)
            .await
            .unwrap()
            .unwrap();
    }
    history.proposal_range(&blob, 0).await.unwrap();
    assert_eq!(EXTRACTIONS.get() - before, versions.len() + 2);

    std::fs::write(work.join("file"), b"sixth").unwrap();
    let save = history
        .capture(&root, &scan(&root, &ScanPolicy::default()).unwrap())
        .await
        .unwrap();
    history.review_range(&save.tree, b"file", 0).await.unwrap();
    history
        .review_range(&versions[0].0, b"file", 0)
        .await
        .unwrap();
    assert_eq!(EXTRACTIONS.get() - before, versions.len() + 4);
    assert_eq!(ranges.0.lock().await.len(), RANGE_SLOTS);
}
