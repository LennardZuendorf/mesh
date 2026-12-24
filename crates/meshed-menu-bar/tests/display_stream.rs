use meshed_menu_bar::{display::DisplayStream, status::FeedState};
use meshed_protocol::{AggregateStateV1, Revision, StatusSnapshotV1};

fn snapshot(sequence: u64) -> StatusSnapshotV1 {
    StatusSnapshotV1 {
        sequence,
        registry_revision: Revision(1),
        aggregate: AggregateStateV1::Pending,
        paused: false,
        current_operation: None,
        repositories: vec![],
    }
}

#[test]
fn display_stream_seeds_and_orders_reconnects() {
    let mut stream = DisplayStream::default();
    let initial = stream.status();
    assert_eq!(initial.revision, "0");
    assert!(!initial.model.connected);
    let updates = [
        FeedState::Current(snapshot(4)),
        FeedState::Current(snapshot(5)),
        FeedState::Unavailable {
            last: Some(snapshot(5)),
        },
        FeedState::Current(snapshot(1)),
    ]
    .map(|state| stream.publish(&state));
    assert_eq!(
        updates.each_ref().map(|u| u.revision.as_str()),
        ["1", "2", "3", "4"]
    );
    assert_eq!(
        updates.each_ref().map(|u| u.model.connected),
        [true, true, false, true]
    );
    assert_eq!(stream.status(), updates[3]);
    let opened = stream.opened();
    assert_eq!(opened.revision, "4");
    assert_eq!(opened.model, updates[3].model);
    assert_eq!(serde_json::to_value(opened).unwrap()["type"], "opened");
}

#[test]
fn wake_rejects_queued_results_until_the_new_feed_reports() {
    use meshed_menu_bar::status::FeedUpdate;
    let mut display = DisplayStream::default();
    let update = |generation, seq| FeedUpdate {
        generation,
        state: FeedState::Current(snapshot(seq)),
    };
    display.accept(&update(0, 4)).unwrap();
    let stale = display.invalidate();
    assert!(!stale.model.connected);
    assert_eq!(stale.model.aggregate, "Unavailable");
    assert!(display.accept(&update(0, 5)).is_none());
    assert_eq!(display.status(), stale);
    display.invalidate();
    assert!(display.accept(&update(1, 6)).is_none());
    assert!(display.accept(&update(2, 1)).unwrap().model.connected);
}
