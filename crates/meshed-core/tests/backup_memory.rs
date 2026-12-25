//! One test per process. Track live Rust allocations separately for scan and
//! capture so the two phases cannot hide each other's peak. Git runs outside
//! this allocator and uses its own bounded I/O contract.
use meshed_core::backup::{
    history::History,
    scan::{ScanPolicy, scan},
};
use std::{
    alloc::{GlobalAlloc, Layout, System},
    fs::{self, File},
    process::Command,
    sync::atomic::{AtomicUsize, Ordering::Relaxed},
};

struct Measured;
#[global_allocator]
static ALLOCATOR: Measured = Measured;
static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

// SAFETY: every allocation and deallocation is forwarded unchanged to System.
// Only non-allocating atomic operations run inside the hooks.
unsafe impl GlobalAlloc for Measured {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            PEAK.fetch_max(
                LIVE.fetch_add(layout.size(), Relaxed) + layout.size(),
                Relaxed,
            );
        }
        ptr
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size(), Relaxed);
        unsafe { System.dealloc(ptr, layout) }
    }
}

fn baseline() -> usize {
    let n = LIVE.load(Relaxed);
    PEAK.store(n, Relaxed);
    n
}

#[tokio::test]
async fn flat_directory_and_held_capture_use_bounded_heap() {
    const FILES: usize = 10_240;
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().canonicalize().unwrap();
    let source = base.join("source");
    let store = base.join("store");
    let history = History::new(&store);
    history.init().await.unwrap();
    fs::create_dir_all(source.join("a")).unwrap();
    let root = File::open(&source).unwrap();
    let policy = ScanPolicy {
        byte_limit: 64,
        exclusions: vec![],
    };
    let name = |n: usize| format!("{n:0240}");
    let first = name(0);
    let last = name(FILES - 1);
    for path in [&first[..], &last, "a/child", "a-", "a0"] {
        fs::write(source.join(path), "saved").unwrap();
    }
    history
        .capture(&root, &scan(&root, &policy).unwrap())
        .await
        .unwrap();
    fs::rename(source.join("a"), base.join("moved")).unwrap();
    fs::remove_file(source.join("a-")).unwrap();
    fs::remove_file(source.join("a0")).unwrap();
    fs::write(source.join("a"), [0; 65]).unwrap();
    fs::write(source.join("fresh"), "new").unwrap();
    for n in 0..FILES {
        fs::write(source.join(name(n)), [0; 65]).unwrap();
    }
    let before = baseline();
    let inventory = scan(&root, &policy).unwrap();
    let scan_peak = PEAK.load(Relaxed).saturating_sub(before);
    let before = baseline();
    let save = history.capture(&root, &inventory).await.unwrap();
    let capture_peak = PEAK.load(Relaxed).saturating_sub(before);
    eprintln!("peak Rust heap growth in bytes: scan {scan_peak}, capture {capture_peak}");
    assert_eq!(save.held.len(), FILES + 1);
    let tree = Command::new("/usr/bin/git")
        .current_dir(&store)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(["ls-tree", "-r", "-z", "--name-only", &save.commit])
        .output()
        .unwrap();
    assert!(tree.status.success());
    assert_eq!(
        tree.stdout,
        format!("{first}\0{last}\0a/child\0fresh\0").as_bytes()
    );
    assert!(scan_peak <= 2 * 1024 * 1024, "scan allocated {scan_peak}");
    assert!(
        capture_peak <= 2 * 1024 * 1024,
        "capture allocated {capture_peak}"
    );
}
