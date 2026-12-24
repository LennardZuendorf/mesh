use meshed_menu_bar::status::{FeedSettings, FeedState, FeedUpdate, run_status_feed};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn cold_start_without_daemon_is_unavailable() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(
        dir.path(),
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )
    .unwrap();
    let (wake_tx, wake) = mpsc::channel(1);
    let (tx, mut rx) = mpsc::channel(2);
    let cancel = CancellationToken::new();
    let task = tokio::spawn(run_status_feed(
        FeedSettings {
            socket: std::fs::canonicalize(dir.path()).unwrap().join("socket"),
            credential: std::fs::canonicalize(dir.path())
                .unwrap()
                .join("credential"),
        },
        wake,
        tx,
        cancel.clone(),
    ));
    assert!(matches!(
        rx.recv().await.map(|u| u.state),
        Some(FeedState::Unavailable { last: None })
    ));
    cancel.cancel();
    drop(wake_tx);
    task.await.unwrap();
}

#[tokio::test]
async fn snapshot_handoff_replays_and_gap_resnapshots() {
    use meshed_protocol::*;
    use std::os::unix::fs::PermissionsExt;
    use tokio::net::UnixListener;
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(
        dir.path(),
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )
    .unwrap();
    let socket = std::fs::canonicalize(dir.path()).unwrap().join("s");
    let credential = std::fs::canonicalize(dir.path()).unwrap().join("c");
    std::fs::write(&credential, [7; 32]).unwrap();
    std::fs::set_permissions(&credential, std::fs::Permissions::from_mode(0o600)).unwrap();
    let listener = UnixListener::bind(&socket).unwrap();
    let peer = tokio::spawn(async move {
        for step in 0..6 {
            let (mut stream, _) = listener.accept().await.unwrap();
            assert!(matches!(
                read_frame::<_, ClientFrameV1>(&mut stream).await.unwrap(),
                ClientFrameV1::Authenticate { .. }
            ));
            write_frame(
                &mut stream,
                &ServerFrameV1::Authenticated {
                    client_id: ClientId("c".into()),
                },
            )
            .await
            .unwrap();
            if step == 1 || step == 4 {
                let request = match read_frame::<_, ClientFrameV1>(&mut stream).await.unwrap() {
                    ClientFrameV1::Request(r) => r,
                    _ => panic!(),
                };
                let sequence = if step == 1 { 4 } else { 8 };
                write_frame(
                    &mut stream,
                    &ServerFrameV1::Response(ResponseV1 {
                        version: 1,
                        request_id: request.request_id,
                        result: Ok(CommandResultV1::Status(snapshot(sequence))),
                    }),
                )
                .await
                .unwrap();
            } else if step == 2 {
                assert_eq!(
                    read_frame::<_, ClientFrameV1>(&mut stream).await.unwrap(),
                    ClientFrameV1::SubscribeConfirmed { after_sequence: 4 }
                );
                for sequence in [5, 7] {
                    if sequence == 7 {
                        confirm(&mut stream, 5).await;
                    }
                    write_frame(
                        &mut stream,
                        &ServerFrameV1::Event(StatusEventV1 {
                            sequence,
                            registry_revision: Revision(1),
                            repository_id: RepoId("r".into()),
                            operation_id: None,
                            status: snapshot(sequence),
                        }),
                    )
                    .await
                    .unwrap();
                }
            } else if step == 5 {
                assert_eq!(
                    read_frame::<_, ClientFrameV1>(&mut stream).await.unwrap(),
                    ClientFrameV1::SubscribeConfirmed { after_sequence: 8 }
                );
                // A restart between status and subscribe can invalidate the
                // original observation without incrementing the sequence.
                let mut current = snapshot(8);
                current.aggregate = AggregateStateV1::Unavailable;
                write_frame(&mut stream, &ServerFrameV1::Subscribed(current))
                    .await
                    .unwrap();
            }
        }
    });
    let (_wake_tx, wake) = mpsc::channel(1);
    let (tx, mut rx) = mpsc::channel(8);
    let cancel = CancellationToken::new();
    let task = tokio::spawn(run_status_feed(
        FeedSettings { socket, credential },
        wake,
        tx,
        cancel.clone(),
    ));
    assert!(matches!(
        rx.recv().await.map(|u| u.state),
        Some(FeedState::Unavailable { last: None })
    ));
    assert!(
        matches!(rx.recv().await.map(|u| u.state), Some(FeedState::Current(s)) if s.sequence == 5)
    );
    assert!(
        matches!(rx.recv().await.map(|u| u.state), Some(FeedState::Unavailable { last: Some(s) }) if s.sequence == 5)
    );
    assert!(matches!(recv_state(&mut rx).await, FeedState::Current(s)
            if s.sequence == 8 && s.aggregate == AggregateStateV1::Unavailable));
    peer.await.unwrap();
    cancel.cancel();
    task.await.unwrap();
}

#[tokio::test]
async fn display_stream_seeds_and_orders_reconnects() {
    use meshed_protocol::*;
    use std::os::unix::fs::PermissionsExt;
    use tokio::net::UnixListener;
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(
        dir.path(),
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )
    .unwrap();
    let socket = std::fs::canonicalize(dir.path()).unwrap().join("s");
    let credential = std::fs::canonicalize(dir.path()).unwrap().join("c");
    std::fs::write(&credential, [7; 32]).unwrap();
    std::fs::set_permissions(&credential, std::fs::Permissions::from_mode(0o600)).unwrap();
    let listener = UnixListener::bind(&socket).unwrap();
    let peer = tokio::spawn(async move {
        for step in 0..6 {
            let (mut stream, _) = listener.accept().await.unwrap();
            assert!(matches!(
                read_frame::<_, ClientFrameV1>(&mut stream).await.unwrap(),
                ClientFrameV1::Authenticate { .. }
            ));
            write_frame(
                &mut stream,
                &ServerFrameV1::Authenticated {
                    client_id: ClientId("c".into()),
                },
            )
            .await
            .unwrap();
            if step == 1 || step == 4 {
                let request = match read_frame::<_, ClientFrameV1>(&mut stream).await.unwrap() {
                    ClientFrameV1::Request(r) => r,
                    _ => panic!(),
                };
                let sequence = if step == 1 { 4 } else { 1 };
                write_frame(
                    &mut stream,
                    &ServerFrameV1::Response(ResponseV1 {
                        version: 1,
                        request_id: request.request_id,
                        result: Ok(CommandResultV1::Status(snapshot(sequence))),
                    }),
                )
                .await
                .unwrap();
            } else if step == 2 {
                assert_eq!(
                    read_frame::<_, ClientFrameV1>(&mut stream).await.unwrap(),
                    ClientFrameV1::SubscribeConfirmed { after_sequence: 4 }
                );
                confirm(&mut stream, 4).await;
                for sequence in [5, 7] {
                    write_frame(
                        &mut stream,
                        &ServerFrameV1::Event(StatusEventV1 {
                            sequence,
                            registry_revision: Revision(1),
                            repository_id: RepoId("r".into()),
                            operation_id: None,
                            status: snapshot(sequence),
                        }),
                    )
                    .await
                    .unwrap();
                }
            } else if step == 5 {
                assert_eq!(
                    read_frame::<_, ClientFrameV1>(&mut stream).await.unwrap(),
                    ClientFrameV1::SubscribeConfirmed { after_sequence: 1 }
                );
                confirm(&mut stream, 1).await;
            }
        }
    });
    let (_wake_tx, wake) = mpsc::channel(1);
    let (tx, mut rx) = mpsc::channel(8);
    let cancel = CancellationToken::new();
    let task = tokio::spawn(run_status_feed(
        FeedSettings { socket, credential },
        wake,
        tx,
        cancel.clone(),
    ));
    let mut display = meshed_menu_bar::display::DisplayStream::default();
    let seed = display.status();
    assert_eq!(seed.revision, "0");
    assert!(!seed.model.connected);
    assert!(matches!(
        rx.recv().await.map(|u| u.state),
        Some(FeedState::Unavailable { last: None })
    ));
    let mut revisions = Vec::new();
    let mut connected = Vec::new();
    for expected in [Some(4), Some(5), None, Some(1)] {
        let state = rx.recv().await.unwrap().state;
        match (&state, expected) {
            (FeedState::Current(s), Some(sequence)) => assert_eq!(s.sequence, sequence),
            (FeedState::Unavailable { last: Some(s) }, None) => assert_eq!(s.sequence, 5),
            _ => panic!("unexpected feed state"),
        }
        let update = display.publish(&state);
        revisions.push(update.revision);
        connected.push(update.model.connected);
    }
    assert_eq!(revisions, ["1", "2", "3", "4"]);
    assert_eq!(connected, [true, true, false, true]);
    assert_eq!(display.status().revision, "4");
    assert_eq!(display.opened().revision, "4");
    assert_eq!(display.opened().model, display.status().model);
    peer.await.unwrap();
    cancel.cancel();
    task.await.unwrap();
}

fn snapshot(sequence: u64) -> meshed_protocol::StatusSnapshotV1 {
    use meshed_protocol::*;
    StatusSnapshotV1 {
        sequence,
        registry_revision: Revision(1),
        aggregate: AggregateStateV1::Pending,
        paused: false,
        current_operation: None,
        repositories: vec![],
    }
}

#[tokio::test]
async fn restart_and_wake_invalidate_before_refresh() {
    use meshed_protocol::*;
    use std::os::unix::fs::PermissionsExt;
    use tokio::{net::UnixListener, sync::oneshot};
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(
        dir.path(),
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )
    .unwrap();
    let socket = std::fs::canonicalize(dir.path()).unwrap().join("s");
    let credential = std::fs::canonicalize(dir.path()).unwrap().join("c");
    std::fs::write(&credential, [7; 32]).unwrap();
    std::fs::set_permissions(&credential, std::fs::Permissions::from_mode(0o600)).unwrap();
    let listener = UnixListener::bind(&socket).unwrap();
    let (release, hold) = oneshot::channel();
    let (subscribed, ready) = oneshot::channel();
    let peer = tokio::spawn(async move {
        let mut hold = Some(hold);
        let mut subscribed = Some(subscribed);
        for step in 0..6 {
            let (mut stream, _) = listener.accept().await.unwrap();
            let _: ClientFrameV1 = read_frame(&mut stream).await.unwrap();
            write_frame(
                &mut stream,
                &ServerFrameV1::Authenticated {
                    client_id: ClientId("c".into()),
                },
            )
            .await
            .unwrap();
            if step == 1 || step == 4 {
                let request = match read_frame::<_, ClientFrameV1>(&mut stream).await.unwrap() {
                    ClientFrameV1::Request(r) => r,
                    _ => panic!(),
                };
                if step == 4 {
                    hold.take().unwrap().await.unwrap();
                }
                write_frame(
                    &mut stream,
                    &ServerFrameV1::Response(ResponseV1 {
                        version: 1,
                        request_id: request.request_id,
                        result: Ok(CommandResultV1::Status(snapshot(if step == 1 {
                            4
                        } else {
                            8
                        }))),
                    }),
                )
                .await
                .unwrap();
            } else if step == 2 || step == 5 {
                let sequence = if step == 2 { 4 } else { 8 };
                assert_eq!(
                    read_frame::<_, ClientFrameV1>(&mut stream).await.unwrap(),
                    ClientFrameV1::SubscribeConfirmed {
                        after_sequence: sequence
                    }
                );
                confirm(&mut stream, sequence).await;
                if step == 2 {
                    subscribed.take().unwrap().send(()).unwrap();
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                }
            }
        }
    });
    let (wake_tx, wake) = mpsc::channel(1);
    let (tx, mut rx) = mpsc::channel(8);
    let cancel = CancellationToken::new();
    let task = tokio::spawn(run_status_feed(
        FeedSettings { socket, credential },
        wake,
        tx,
        cancel.clone(),
    ));
    assert!(matches!(
        rx.recv().await.map(|u| u.state),
        Some(FeedState::Unavailable { last: None })
    ));
    assert!(
        matches!(rx.recv().await.map(|u| u.state), Some(FeedState::Current(s)) if s.sequence == 4)
    );
    ready.await.unwrap();
    wake_tx.send(1).await.unwrap();
    assert!(
        matches!(rx.recv().await.map(|u| u.state), Some(FeedState::Unavailable { last: Some(s) }) if s.sequence == 4)
    );
    release.send(()).unwrap();
    assert!(
        matches!(rx.recv().await.map(|u| u.state), Some(FeedState::Current(s)) if s.sequence == 8)
    );
    cancel.cancel();
    task.await.unwrap();
    peer.abort();
}

#[tokio::test]
async fn authentication_failure_waits_and_wake_retries() {
    use meshed_protocol::*;
    use std::os::unix::fs::PermissionsExt;
    use tokio::net::UnixListener;
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(
        dir.path(),
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )
    .unwrap();
    let socket = std::fs::canonicalize(dir.path()).unwrap().join("s");
    let credential = std::fs::canonicalize(dir.path()).unwrap().join("c");
    std::fs::write(&credential, [7; 32]).unwrap();
    std::fs::set_permissions(&credential, std::fs::Permissions::from_mode(0o600)).unwrap();
    let listener = UnixListener::bind(&socket).unwrap();
    let (wake_tx, wake) = mpsc::channel(1);
    let (tx, mut rx) = mpsc::channel(1);
    let cancel = CancellationToken::new();
    let task = tokio::spawn(run_status_feed(
        FeedSettings { socket, credential },
        wake,
        tx,
        cancel.clone(),
    ));
    assert!(matches!(
        rx.recv().await.map(|u| u.state),
        Some(FeedState::Unavailable { last: None })
    ));
    let (mut stream, _) = listener.accept().await.unwrap();
    let _: ClientFrameV1 = read_frame(&mut stream).await.unwrap();
    write_frame(&mut stream, &ServerFrameV1::Error(ApiErrorV1::Unauthorized))
        .await
        .unwrap();
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(100), listener.accept())
            .await
            .is_err()
    );
    wake_tx.send(1).await.unwrap();
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(500), listener.accept())
            .await
            .is_ok()
    );
    cancel.cancel();
    tokio::time::timeout(std::time::Duration::from_secs(1), task)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn cancellation_interrupts_full_output_channel() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(
        dir.path(),
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )
    .unwrap();
    let (_wake_tx, wake) = mpsc::channel(1);
    let (tx, _rx) = mpsc::channel(1);
    tx.send(FeedUpdate {
        generation: 0,
        state: FeedState::Unavailable { last: None },
    })
    .await
    .unwrap();
    let cancel = CancellationToken::new();
    let task = tokio::spawn(run_status_feed(
        FeedSettings {
            socket: std::fs::canonicalize(dir.path()).unwrap().join("s"),
            credential: std::fs::canonicalize(dir.path()).unwrap().join("c"),
        },
        wake,
        tx,
        cancel.clone(),
    ));
    cancel.cancel();
    tokio::time::timeout(std::time::Duration::from_secs(1), task)
        .await
        .unwrap()
        .unwrap();
}

async fn confirm(stream: &mut tokio::net::UnixStream, sequence: u64) {
    use meshed_protocol::{ServerFrameV1, write_frame};
    write_frame(stream, &ServerFrameV1::Subscribed(snapshot(sequence)))
        .await
        .unwrap();
}

async fn serve_cycle(listener: &tokio::net::UnixListener, sequence: u64) -> tokio::net::UnixStream {
    let mut stream = start_cycle(listener, sequence).await;
    confirm(&mut stream, sequence).await;
    stream
}

async fn start_cycle(listener: &tokio::net::UnixListener, sequence: u64) -> tokio::net::UnixStream {
    use meshed_protocol::*;
    for step in 0..3 {
        let (mut stream, _) =
            tokio::time::timeout(std::time::Duration::from_secs(3), listener.accept())
                .await
                .unwrap()
                .unwrap();
        let _: ClientFrameV1 = read_frame(&mut stream).await.unwrap();
        write_frame(
            &mut stream,
            &ServerFrameV1::Authenticated {
                client_id: ClientId("c".into()),
            },
        )
        .await
        .unwrap();
        if step == 1 {
            let ClientFrameV1::Request(request) = read_frame(&mut stream).await.unwrap() else {
                panic!()
            };
            write_frame(
                &mut stream,
                &ServerFrameV1::Response(ResponseV1 {
                    version: 1,
                    request_id: request.request_id,
                    result: Ok(CommandResultV1::Status(snapshot(sequence))),
                }),
            )
            .await
            .unwrap();
        } else if step == 2 {
            assert_eq!(
                read_frame::<_, ClientFrameV1>(&mut stream).await.unwrap(),
                ClientFrameV1::SubscribeConfirmed {
                    after_sequence: sequence
                }
            );
            return stream;
        }
    }
    unreachable!()
}

#[tokio::test]
async fn rejected_and_closed_subscriptions_invalidate_and_rate_limit() {
    use meshed_protocol::{ApiErrorV1, ServerFrameV1, write_frame};
    use std::{os::unix::fs::PermissionsExt, time::Duration};
    use tokio::net::UnixListener;
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(
        dir.path(),
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )
    .unwrap();
    let socket = std::fs::canonicalize(dir.path()).unwrap().join("s");
    let credential = std::fs::canonicalize(dir.path()).unwrap().join("c");
    std::fs::write(&credential, [7; 32]).unwrap();
    std::fs::set_permissions(&credential, std::fs::Permissions::from_mode(0o600)).unwrap();
    let listener = UnixListener::bind(&socket).unwrap();
    let (_wake_tx, wake) = mpsc::channel(1);
    let (tx, mut rx) = mpsc::channel(8);
    let cancel = CancellationToken::new();
    let task = tokio::spawn(run_status_feed(
        FeedSettings { socket, credential },
        wake,
        tx,
        cancel.clone(),
    ));
    assert!(matches!(
        recv_state(&mut rx).await,
        FeedState::Unavailable { last: None }
    ));
    for sequence in [4, 8, 9, 10, 11] {
        let mut stream = start_cycle(&listener, sequence).await;
        let rejection = match sequence {
            4 => Some(ServerFrameV1::Error(ApiErrorV1::Unauthorized)),
            8 => None, // EOF before confirmation
            // Older V1 daemons return InvalidRequest for an unknown frame.
            9 => Some(ServerFrameV1::Error(ApiErrorV1::InvalidRequest)),
            10 => Some(ServerFrameV1::Subscribed(snapshot(11))),
            _ => Some(ServerFrameV1::ResyncRequired {
                oldest_sequence: 15,
                latest_sequence: 17,
            }),
        };
        if let Some(frame) = rejection {
            write_frame(&mut stream, &frame).await.unwrap();
        }
        drop(stream);
        assert!(
            tokio::time::timeout(Duration::from_millis(150), listener.accept())
                .await
                .is_err()
        );
        assert!(rx.is_empty(), "unconfirmed snapshot reached the display");
    }
    let _accepted = serve_cycle(&listener, 12).await;
    assert!(matches!(recv_state(&mut rx).await, FeedState::Current(s) if s.sequence == 12));
    cancel.cancel();
    tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn queued_wake_precedes_backpressured_current() {
    use meshed_protocol::*;
    use std::{os::unix::fs::PermissionsExt, time::Duration};
    use tokio::net::UnixListener;
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(
        dir.path(),
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )
    .unwrap();
    let socket = std::fs::canonicalize(dir.path()).unwrap().join("s");
    let credential = std::fs::canonicalize(dir.path()).unwrap().join("c");
    std::fs::write(&credential, [7; 32]).unwrap();
    std::fs::set_permissions(&credential, std::fs::Permissions::from_mode(0o600)).unwrap();
    let listener = UnixListener::bind(&socket).unwrap();
    let (wake_tx, wake) = mpsc::channel(1);
    let (tx, mut rx) = mpsc::channel(1);
    let cancel = CancellationToken::new();
    let task = tokio::spawn(run_status_feed(
        FeedSettings { socket, credential },
        wake,
        tx,
        cancel.clone(),
    ));
    assert!(matches!(
        recv_state(&mut rx).await,
        FeedState::Unavailable { last: None }
    ));
    let mut stream = serve_cycle(&listener, 4).await;
    assert!(matches!(recv_state(&mut rx).await, FeedState::Current(s) if s.sequence == 4));
    for sequence in [5, 6] {
        write_frame(
            &mut stream,
            &ServerFrameV1::Event(StatusEventV1 {
                sequence,
                registry_revision: Revision(1),
                repository_id: RepoId("r".into()),
                operation_id: None,
                status: snapshot(sequence),
            }),
        )
        .await
        .unwrap();
    }
    tokio::time::timeout(Duration::from_secs(3), async {
        while rx.len() != 1 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let mut display = meshed_menu_bar::display::DisplayStream::default();
    display.invalidate();
    wake_tx.send(display.generation()).await.unwrap();
    let queued = recv_update(&mut rx).await;
    assert!(matches!(&queued.state, FeedState::Current(s) if s.sequence == 5));
    assert!(display.accept(&queued).is_none());
    let stale = recv_update(&mut rx).await;
    assert!(matches!(&stale.state, FeedState::Unavailable { last: Some(s) } if s.sequence == 5));
    assert!(!display.accept(&stale).unwrap().model.connected);
    let _fresh = serve_cycle(&listener, 1).await;
    assert!(
        display
            .accept(&recv_update(&mut rx).await)
            .unwrap()
            .model
            .connected
    );
    cancel.cancel();
    tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap();
}

async fn recv_state(rx: &mut mpsc::Receiver<FeedUpdate>) -> FeedState {
    recv_update(rx).await.state
}

async fn recv_update(rx: &mut mpsc::Receiver<FeedUpdate>) -> FeedUpdate {
    tokio::time::timeout(std::time::Duration::from_secs(3), rx.recv())
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn rejects_hard_linked_credential_until_fixed() {
    use std::{os::unix::fs::PermissionsExt, time::Duration};
    use tokio::net::UnixListener;
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(
        dir.path(),
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )
    .unwrap();
    let runtime = std::fs::canonicalize(dir.path()).unwrap();
    let socket = runtime.join("s");
    let credential = runtime.join("c");
    std::fs::write(&credential, [7; 32]).unwrap();
    std::fs::set_permissions(&credential, std::fs::Permissions::from_mode(0o600)).unwrap();
    let alias = runtime.join("alias");
    std::fs::hard_link(&credential, &alias).unwrap();
    let listener = UnixListener::bind(&socket).unwrap();
    let (wake_tx, wake) = mpsc::channel(1);
    let (tx, mut rx) = mpsc::channel(1);
    let cancel = CancellationToken::new();
    let task = tokio::spawn(run_status_feed(
        FeedSettings { socket, credential },
        wake,
        tx,
        cancel.clone(),
    ));
    assert!(matches!(
        recv_state(&mut rx).await,
        FeedState::Unavailable { last: None }
    ));
    assert!(
        tokio::time::timeout(Duration::from_millis(150), listener.accept())
            .await
            .is_err()
    );
    std::fs::remove_file(alias).unwrap();
    wake_tx.send(1).await.unwrap();
    assert!(
        tokio::time::timeout(Duration::from_secs(2), listener.accept())
            .await
            .is_ok()
    );
    cancel.cancel();
    tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn replacement_socket_refreshes_after_disconnect() {
    use std::{os::unix::fs::PermissionsExt, time::Duration};
    use tokio::net::UnixListener;
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let runtime = std::fs::canonicalize(dir.path()).unwrap();
    let socket = runtime.join("s");
    let credential = runtime.join("c");
    std::fs::write(&credential, [7; 32]).unwrap();
    std::fs::set_permissions(&credential, std::fs::Permissions::from_mode(0o600)).unwrap();
    let listener = UnixListener::bind(&socket).unwrap();
    let (_wake_tx, wake) = mpsc::channel(1);
    let (tx, mut rx) = mpsc::channel(8);
    let cancel = CancellationToken::new();
    let task = tokio::spawn(run_status_feed(
        FeedSettings {
            socket: socket.clone(),
            credential,
        },
        wake,
        tx,
        cancel.clone(),
    ));
    assert!(matches!(
        recv_state(&mut rx).await,
        FeedState::Unavailable { last: None }
    ));
    let stream = serve_cycle(&listener, 4).await;
    assert!(matches!(recv_state(&mut rx).await, FeedState::Current(s) if s.sequence == 4));
    drop(stream);
    drop(listener);
    std::fs::remove_file(&socket).unwrap();
    let replacement = UnixListener::bind(&socket).unwrap();
    assert!(
        matches!(recv_state(&mut rx).await, FeedState::Unavailable { last: Some(s) } if s.sequence == 4)
    );
    let _stream = serve_cycle(&replacement, 8).await;
    assert!(matches!(recv_state(&mut rx).await, FeedState::Current(s) if s.sequence == 8));
    cancel.cancel();
    tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap();
}
