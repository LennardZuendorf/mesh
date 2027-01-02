use meshed_client::DaemonClient;
#[tokio::test]
async fn absent_socket_returns_error() {
    assert!(
        DaemonClient::connect(
            std::path::Path::new("/nonexistent/meshed.sock"),
            vec![].into()
        )
        .await
        .is_err()
    );
}

#[tokio::test]
async fn pinned_client_rejects_a_competing_process_and_endpoint_replacement_before_send() {
    use meshed_client::{ClientError, RequestError};
    use meshed_protocol::*;
    use std::os::unix::fs::MetadataExt;
    use tokio::{io::AsyncReadExt, net::UnixListener};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("socket");
    let listener = UnixListener::bind(&path).unwrap();
    let meta = dir.path().metadata().unwrap();
    let socket = path.symlink_metadata().unwrap();
    let endpoint = [meta.dev(), meta.ino(), socket.dev(), socket.ino()];
    let pid = std::process::id();

    let server = async {
        let (mut foreign, _) = listener.accept().await.unwrap();
        assert_eq!(foreign.read(&mut [0]).await.unwrap(), 0);
        let (mut reviewed, _) = listener.accept().await.unwrap();
        assert!(matches!(
            read_frame::<_, ClientFrameV1>(&mut reviewed).await.unwrap(),
            ClientFrameV1::Authenticate { .. }
        ));
        write_frame(
            &mut reviewed,
            &ServerFrameV1::Authenticated {
                client_id: ClientId("reviewed".into()),
            },
        )
        .await
        .unwrap();
    };
    let client = async {
        assert!(matches!(
            DaemonClient::connect_pinned(&path, vec![1].into(), endpoint, Some(pid + 1)).await,
            Err(ClientError::UntrustedPeer)
        ));
        let (client, peer) =
            DaemonClient::connect_pinned(&path, vec![1].into(), endpoint, Some(pid))
                .await
                .unwrap();
        assert_eq!(peer.pid, pid);
        client
    };
    let ((), client) = tokio::join!(server, client);
    // Keep the old socket inode allocated so this replacement cannot reuse it.
    std::fs::rename(&path, dir.path().join("reviewed")).unwrap();
    let _replacement = UnixListener::bind(&path).unwrap();
    let request = RequestV1 {
        version: VERSION,
        request_id: RequestId("requested-after-approval".into()),
        idempotency_key: None,
        command: CommandV1::Status,
    };
    assert!(matches!(
        client
            .request_until(
                request,
                tokio::time::Instant::now() + std::time::Duration::from_secs(5)
            )
            .await,
        Err(RequestError::BeforeSend(ClientError::UntrustedPeer))
    ));
}

#[tokio::test]
async fn request_rejects_mismatched_correlation_and_connection_eof() {
    use meshed_protocol::*;
    use tokio::net::UnixListener;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("s");
    let listener = UnixListener::bind(&path).unwrap();
    let peer = tokio::spawn(async move {
        for step in 0..3 {
            let (mut socket, _) = listener.accept().await.unwrap();
            assert!(matches!(
                read_frame::<_, ClientFrameV1>(&mut socket).await.unwrap(),
                ClientFrameV1::Authenticate { .. }
            ));
            write_frame(
                &mut socket,
                &ServerFrameV1::Authenticated {
                    client_id: ClientId("client".into()),
                },
            )
            .await
            .unwrap();
            if step > 0 {
                let request = read_frame::<_, ClientFrameV1>(&mut socket).await.unwrap();
                assert!(matches!(request, ClientFrameV1::Request(_)));
                if step == 1 {
                    write_frame(
                        &mut socket,
                        &ServerFrameV1::Response(ResponseV1 {
                            version: 1,
                            request_id: RequestId("other".into()),
                            result: Err(ApiErrorV1::InvalidRequest),
                        }),
                    )
                    .await
                    .unwrap();
                }
            }
        }
    });
    let client = DaemonClient::connect(&path, vec![1].into()).await.unwrap();
    let request = RequestV1 {
        version: 1,
        request_id: RequestId("wanted".into()),
        idempotency_key: None,
        command: CommandV1::Status,
    };
    assert!(matches!(
        client.request(request.clone()).await,
        Err(meshed_client::ClientError::Correlation)
    ));
    assert!(matches!(
        client.request(request).await,
        Err(meshed_client::ClientError::Eof)
    ));
    peer.await.unwrap();
}

#[tokio::test]
async fn subscription_forwards_cursor_and_detects_gaps_and_resync() {
    use meshed_protocol::*;
    use tokio::net::UnixListener;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("s");
    let listener = UnixListener::bind(&path).unwrap();
    let peer = tokio::spawn(async move {
        for step in 0..3 {
            let (mut socket, _) = listener.accept().await.unwrap();
            let _: ClientFrameV1 = read_frame(&mut socket).await.unwrap();
            write_frame(
                &mut socket,
                &ServerFrameV1::Authenticated {
                    client_id: ClientId("c".into()),
                },
            )
            .await
            .unwrap();
            if step > 0 {
                assert_eq!(
                    read_frame::<_, ClientFrameV1>(&mut socket).await.unwrap(),
                    ClientFrameV1::Subscribe {
                        after_sequence: Some(4)
                    }
                );
                let frame = if step == 1 {
                    ServerFrameV1::Event(StatusEventV1 {
                        sequence: 6,
                        registry_revision: Revision(1),
                        repository_id: RepoId("r".into()),
                        operation_id: None,
                        status: StatusSnapshotV1 {
                            sequence: 6,
                            registry_revision: Revision(1),
                            aggregate: AggregateStateV1::Pending,
                            paused: false,
                            current_operation: None,
                            repositories: vec![],
                        },
                    })
                } else {
                    ServerFrameV1::ResyncRequired {
                        oldest_sequence: 8,
                        latest_sequence: 10,
                    }
                };
                write_frame(&mut socket, &frame).await.unwrap();
            }
        }
    });
    let client = DaemonClient::connect(&path, vec![1].into()).await.unwrap();
    let mut stream = client.subscribe(Some(4)).await.unwrap();
    assert!(matches!(
        stream.next().await,
        Err(meshed_client::ClientError::SequenceGap {
            expected: 5,
            actual: 6
        })
    ));
    let mut stream = client.subscribe(Some(4)).await.unwrap();
    assert!(matches!(
        stream.next().await,
        Err(meshed_client::ClientError::ResyncRequired {
            oldest_sequence: 8,
            latest_sequence: 10
        })
    ));
    peer.await.unwrap();
}

#[tokio::test]
async fn cancelled_partial_frame_invalidates_subscription() {
    use meshed_protocol::*;
    use tokio::{io::AsyncWriteExt, net::UnixListener};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("s");
    let listener = UnixListener::bind(&path).unwrap();
    let peer = tokio::spawn(async move {
        for step in 0..2 {
            let (mut socket, _) = listener.accept().await.unwrap();
            let _: ClientFrameV1 = read_frame(&mut socket).await.unwrap();
            write_frame(
                &mut socket,
                &ServerFrameV1::Authenticated {
                    client_id: ClientId("c".into()),
                },
            )
            .await
            .unwrap();
            if step == 1 {
                let _: ClientFrameV1 = read_frame(&mut socket).await.unwrap();
                socket.write_all(&[0, 0]).await.unwrap();
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
        }
    });
    let client = DaemonClient::connect(&path, vec![1].into()).await.unwrap();
    let mut stream = client.subscribe(Some(4)).await.unwrap();
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(20), stream.next())
            .await
            .is_err()
    );
    assert!(matches!(
        stream.next().await,
        Err(meshed_client::ClientError::StreamInvalidated)
    ));
    peer.await.unwrap();
}

#[tokio::test]
async fn unknown_result_is_a_typed_protocol_error() {
    use meshed_protocol::*;
    use tokio::{io::AsyncWriteExt, net::UnixListener};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("s");
    let listener = UnixListener::bind(&path).unwrap();
    let peer = tokio::spawn(async move {
        for step in 0..2 {
            let (mut socket, _) = listener.accept().await.unwrap();
            let _: ClientFrameV1 = read_frame(&mut socket).await.unwrap();
            write_frame(
                &mut socket,
                &ServerFrameV1::Authenticated {
                    client_id: ClientId("c".into()),
                },
            )
            .await
            .unwrap();
            if step == 1 {
                let _: ClientFrameV1 = read_frame(&mut socket).await.unwrap();
                let payload =
                    br#"{"response":{"version":1,"request_id":"r","result":{"Ok":{"future":{}}}}}"#;
                socket.write_u32(payload.len() as u32).await.unwrap();
                socket.write_all(payload).await.unwrap();
            }
        }
    });
    let client = DaemonClient::connect(&path, vec![1].into()).await.unwrap();
    let req = RequestV1 {
        version: 1,
        request_id: RequestId("r".into()),
        idempotency_key: None,
        command: CommandV1::Status,
    };
    assert!(matches!(
        client.request(req).await,
        Err(meshed_client::ClientError::UnsupportedResult)
    ));
    peer.await.unwrap();
}

#[tokio::test]
async fn handshake_preserves_typed_rejection() {
    use meshed_protocol::*;
    use tokio::net::UnixListener;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("s");
    let listener = UnixListener::bind(&path).unwrap();
    let peer = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let _: ClientFrameV1 = read_frame(&mut socket).await.unwrap();
        write_frame(&mut socket, &ServerFrameV1::Error(ApiErrorV1::Unauthorized))
            .await
            .unwrap();
    });
    assert!(matches!(
        DaemonClient::connect(&path, vec![1].into()).await,
        Err(meshed_client::ClientError::Api(ApiErrorV1::Unauthorized))
    ));
    peer.await.unwrap();
}

mod watch_and_deadlines {
    use meshed_client::{ClientError, DaemonClient, RequestError};
    use meshed_protocol::*;
    use std::time::Duration;
    use tokio::{
        net::{UnixListener, UnixStream},
        time::{Instant, sleep, timeout},
    };

    async fn accept(listener: &UnixListener) -> UnixStream {
        let (mut socket, _) = timeout(Duration::from_secs(5), listener.accept())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            read_frame::<_, ClientFrameV1>(&mut socket).await.unwrap(),
            ClientFrameV1::Authenticate {
                version: VERSION,
                ..
            }
        ));
        write_frame(
            &mut socket,
            &ServerFrameV1::Authenticated {
                client_id: ClientId("test".into()),
            },
        )
        .await
        .unwrap();
        socket
    }

    async fn fixture() -> (tempfile::TempDir, UnixListener, DaemonClient) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s");
        let listener = UnixListener::bind(&path).unwrap();
        let (client, _) = tokio::join!(
            DaemonClient::connect(&path, vec![1].into()),
            accept(&listener)
        );
        (dir, listener, client.unwrap())
    }

    async fn request(socket: &mut UnixStream) -> RequestV1 {
        let ClientFrameV1::Request(req) = read_frame(socket).await.unwrap() else {
            panic!("expected request")
        };
        req
    }

    fn pause() -> RequestV1 {
        RequestV1 {
            version: VERSION,
            request_id: RequestId("pause".into()),
            idempotency_key: Some(IdempotencyKey("key".into())),
            command: CommandV1::Pause {
                repo_id: RepoId("notes".into()),
            },
        }
    }

    fn snapshot(sequence: u64, revision: u64) -> StatusSnapshotV1 {
        StatusSnapshotV1 {
            sequence,
            registry_revision: Revision(revision),
            aggregate: AggregateStateV1::Pending,
            paused: false,
            current_operation: None,
            repositories: vec![],
        }
    }

    fn event(sequence: u64, outer: u64, inner: u64) -> ServerFrameV1 {
        ServerFrameV1::Event(StatusEventV1 {
            sequence,
            registry_revision: Revision(outer),
            repository_id: RepoId("notes".into()),
            operation_id: None,
            status: snapshot(sequence, inner),
        })
    }

    #[tokio::test]
    async fn one_socket_handoff_checks_cursor_and_revision_from_snapshot_onward() {
        let (_dir, listener, client) = fixture().await;
        let peer = tokio::spawn(async move {
            let mut ids = std::collections::HashSet::new();
            for frames in [
                vec![event(5, 2, 1)],
                vec![event(5, 1, 1)],
                vec![event(5, 3, 3), event(6, 2, 2)],
            ] {
                let mut socket = accept(&listener).await;
                let req = request(&mut socket).await;
                assert_eq!(req.command, CommandV1::Status);
                assert!(ids.insert(req.request_id.clone()));
                write_frame(
                    &mut socket,
                    &ServerFrameV1::Response(ResponseV1 {
                        version: VERSION,
                        request_id: req.request_id,
                        result: Ok(CommandResultV1::Status(snapshot(4, 2))),
                    }),
                )
                .await
                .unwrap();
                assert_eq!(
                    read_frame::<_, ClientFrameV1>(&mut socket).await.unwrap(),
                    ClientFrameV1::Subscribe {
                        after_sequence: Some(4)
                    }
                );
                for frame in frames {
                    write_frame(&mut socket, &frame).await.unwrap();
                }
            }
        });
        for i in 0..3 {
            let (initial, mut stream) = client.snapshot_and_subscribe().await.unwrap();
            assert_eq!(initial, snapshot(4, 2));
            if i == 2 {
                assert_eq!(stream.next().await.unwrap().status, snapshot(5, 3));
            }
            assert!(matches!(
                stream.next().await,
                Err(ClientError::InvalidEventSequence)
            ));
            assert!(matches!(
                stream.next().await,
                Err(ClientError::StreamInvalidated)
            ));
        }
        peer.await.unwrap();
    }

    async fn confirmed_peer(listener: &UnixListener) -> UnixStream {
        let mut socket = accept(listener).await;
        let req = request(&mut socket).await;
        assert_eq!(req.command, CommandV1::Status);
        write_frame(
            &mut socket,
            &ServerFrameV1::Response(ResponseV1 {
                version: VERSION,
                request_id: req.request_id,
                result: Ok(CommandResultV1::Status(snapshot(4, 2))),
            }),
        )
        .await
        .unwrap();
        assert_eq!(
            read_frame::<_, ClientFrameV1>(&mut socket).await.unwrap(),
            ClientFrameV1::SubscribeConfirmed { after_sequence: 4 }
        );
        socket
    }

    #[tokio::test]
    async fn confirmed_handoff_waits_for_replay_and_tracks_live_cursor_on_one_socket() {
        let (_dir, listener, client) = fixture().await;
        let mut pending = std::pin::pin!(client.snapshot_and_subscribe_confirmed());
        let mut socket = tokio::select! {
            _ = &mut pending => panic!("missing confirmation"),
            socket = confirmed_peer(&listener) => socket,
        };
        write_frame(&mut socket, &event(5, 3, 3)).await.unwrap();
        assert!(
            timeout(Duration::from_millis(30), &mut pending)
                .await
                .is_err()
        );
        let mut current = snapshot(5, 3);
        current.paused = true;
        write_frame(&mut socket, &ServerFrameV1::Subscribed(current.clone()))
            .await
            .unwrap();
        let (initial, mut stream) = pending.await.unwrap();
        assert_eq!(initial, current);
        write_frame(&mut socket, &event(6, 4, 4)).await.unwrap();
        assert_eq!(stream.next().await.unwrap().status, snapshot(6, 4));
        write_frame(&mut socket, &event(7, 3, 3)).await.unwrap();
        assert!(matches!(
            stream.next().await,
            Err(ClientError::InvalidEventSequence)
        ));
    }

    #[tokio::test]
    async fn confirmed_handoff_rejects_malformed_or_incomplete_replay() {
        let (_dir, listener, client) = fixture().await;
        let mut nested = event(5, 3, 3);
        if let ServerFrameV1::Event(e) = &mut nested {
            e.status.sequence = 4;
        }
        let reject = async |frames: Vec<ServerFrameV1>| {
            let (result, ()) = tokio::join!(client.snapshot_and_subscribe_confirmed(), async {
                let mut socket = confirmed_peer(&listener).await;
                for frame in frames {
                    write_frame(&mut socket, &frame).await.unwrap();
                }
            });
            result.err().expect("accepted invalid replay")
        };
        assert!(matches!(
            reject(vec![event(6, 3, 3)]).await,
            ClientError::SequenceGap {
                expected: 5,
                actual: 6
            }
        ));
        for frames in [
            vec![nested],
            vec![event(5, 2, 1)],
            vec![event(5, 1, 1)],
            vec![event(5, 3, 3), event(6, 2, 2)],
        ] {
            assert!(matches!(
                reject(frames).await,
                ClientError::InvalidEventSequence
            ));
        }
        for frames in [
            vec![event(5, 3, 3), ServerFrameV1::Subscribed(snapshot(4, 3))],
            vec![event(5, 3, 3), ServerFrameV1::Subscribed(snapshot(5, 2))],
            vec![ServerFrameV1::Subscribed(snapshot(4, 3))],
        ] {
            assert!(matches!(reject(frames).await, ClientError::InvalidCursor));
        }
        assert!(matches!(
            reject(vec![ServerFrameV1::ResyncRequired {
                oldest_sequence: 6,
                latest_sequence: 8,
            }])
            .await,
            ClientError::ResyncRequired { .. }
        ));
        for error in [ApiErrorV1::InvalidRequest, ApiErrorV1::UnsupportedCommand] {
            assert!(matches!(
                reject(vec![ServerFrameV1::Error(error)]).await,
                ClientError::ConfirmationUnsupported
            ));
        }
        assert!(matches!(
            reject(vec![ServerFrameV1::Error(ApiErrorV1::Unauthorized)]).await,
            ClientError::Api(ApiErrorV1::Unauthorized)
        ));
        assert!(matches!(
            reject(vec![event(5, 3, 3)]).await,
            ClientError::Eof
        ));
    }

    #[tokio::test]
    async fn confirmed_handoff_keeps_the_status_deadline_during_replay() {
        let (_dir, listener, client) = fixture().await;
        let peer = tokio::spawn(async move {
            sleep(Duration::from_secs(2)).await;
            let mut socket = confirmed_peer(&listener).await;
            write_frame(&mut socket, &event(5, 3, 3)).await.unwrap();
            socket
        });
        let mut pending = std::pin::pin!(client.snapshot_and_subscribe_confirmed());
        let mut socket = tokio::select! {
            _ = &mut pending => panic!("missing confirmation"),
            socket = peer => socket.unwrap(),
        };
        // Queue confirmation after the original five seconds but before a
        // new five-second replay timeout would expire.
        sleep(Duration::from_millis(3300)).await;
        write_frame(&mut socket, &ServerFrameV1::Subscribed(snapshot(5, 3)))
            .await
            .unwrap();
        assert!(matches!(pending.await, Err(ClientError::Timeout)));
    }

    #[tokio::test]
    async fn confirmed_menu_cursor_seeds_live_revision_even_without_replay() {
        let (_dir, listener, client) = fixture().await;
        let peer = tokio::spawn(async move {
            let mut socket = accept(&listener).await;
            assert_eq!(
                read_frame::<_, ClientFrameV1>(&mut socket).await.unwrap(),
                ClientFrameV1::SubscribeConfirmed { after_sequence: 0 }
            );
            write_frame(&mut socket, &ServerFrameV1::Subscribed(snapshot(0, 3)))
                .await
                .unwrap();
            write_frame(&mut socket, &event(1, 2, 2)).await.unwrap();
        });
        let (initial, mut stream) = client.subscribe_confirmed(0).await.unwrap();
        assert_eq!(initial, snapshot(0, 3));
        assert!(matches!(
            stream.next().await,
            Err(ClientError::InvalidEventSequence)
        ));
        peer.await.unwrap();
    }

    #[tokio::test]
    async fn snapshot_rejects_wrong_result_and_uncorrelated_errors_are_typed() {
        let (_dir, listener, client) = fixture().await;
        let peer = tokio::spawn(async move {
            let mut socket = accept(&listener).await;
            let req = request(&mut socket).await;
            write_frame(
                &mut socket,
                &ServerFrameV1::Response(ResponseV1 {
                    version: VERSION,
                    request_id: req.request_id,
                    result: Ok(CommandResultV1::Repositories(serde_json::json!([]))),
                }),
            )
            .await
            .unwrap();
            let mut socket = accept(&listener).await;
            request(&mut socket).await;
            write_frame(&mut socket, &ServerFrameV1::Error(ApiErrorV1::Unauthorized))
                .await
                .unwrap();
            let mut socket = accept(&listener).await;
            let _: ClientFrameV1 = read_frame(&mut socket).await.unwrap();
            write_frame(
                &mut socket,
                &ServerFrameV1::Error(ApiErrorV1::UnsupportedCommand),
            )
            .await
            .unwrap();
        });
        assert!(matches!(
            client.snapshot_and_subscribe().await,
            Err(ClientError::UnsupportedResult)
        ));
        assert!(matches!(
            client
                .request_until(pause(), Instant::now() + Duration::from_secs(2))
                .await,
            Err(RequestError::AfterSend(ClientError::Api(
                ApiErrorV1::Unauthorized
            )))
        ));
        let mut stream = client.subscribe(None).await.unwrap();
        assert!(matches!(
            stream.next().await,
            Err(ClientError::Api(ApiErrorV1::UnsupportedCommand))
        ));
        peer.await.unwrap();
    }

    #[tokio::test]
    async fn deadlines_distinguish_no_submission_from_lost_or_late_reply() {
        let (_dir, listener, client) = fixture().await;
        assert!(matches!(
            client.request_until(pause(), Instant::now()).await,
            Err(RequestError::BeforeSend(ClientError::Timeout))
        ));
        let peer = tokio::spawn(async move {
            let mut socket = accept(&listener).await;
            assert_eq!(request(&mut socket).await, pause());
            drop(socket);
            let mut socket = accept(&listener).await;
            assert_eq!(request(&mut socket).await, pause());
            sleep(Duration::from_millis(300)).await;
        });
        assert!(matches!(
            client
                .request_until(pause(), Instant::now() + Duration::from_secs(2))
                .await,
            Err(RequestError::AfterSend(ClientError::Eof))
        ));
        assert!(matches!(
            client
                .request_until(pause(), Instant::now() + Duration::from_millis(150))
                .await,
            Err(RequestError::AfterSend(ClientError::Timeout))
        ));
        peer.await.unwrap();
        assert!(matches!(
            client
                .request_until(pause(), Instant::now() + Duration::from_secs(2))
                .await,
            Err(RequestError::BeforeSend(ClientError::Connect(_)))
        ));
    }

    #[tokio::test]
    async fn queued_reply_cannot_win_after_the_request_deadline() {
        let (_dir, listener, client) = fixture().await;
        let deadline = Instant::now() + Duration::from_millis(500);
        let mut pending = std::pin::pin!(client.request_until(pause(), deadline));
        let (mut socket, req) = tokio::select! {
            result = &mut pending => panic!("unexpected early result {result:?}"),
            pair = async {
                let mut socket = accept(&listener).await;
                let req = request(&mut socket).await;
                (socket,req)
            } => pair,
        };
        write_frame(
            &mut socket,
            &ServerFrameV1::Response(ResponseV1 {
                version: VERSION,
                request_id: req.request_id,
                result: Ok(CommandResultV1::Operation(OperationSnapshot {
                    operation_id: OperationId("completed".into()),
                    state: OperationState::Succeeded,
                    result: None,
                })),
            }),
        )
        .await
        .unwrap();
        // Both socket and timer are ready on the next poll, as after suspension.
        tokio::time::sleep_until(deadline).await;
        assert!(matches!(
            pending.await,
            Err(RequestError::AfterSend(ClientError::Timeout))
        ));
    }

    #[tokio::test]
    async fn queued_authentication_cannot_win_after_initial_connect_cap() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s");
        let listener = UnixListener::bind(&path).unwrap();
        let mut pending = std::pin::pin!(DaemonClient::connect(&path, vec![1].into()));
        let _socket = tokio::select! {
            _ = &mut pending => panic!("unexpected early connection result"),
            socket = accept(&listener) => socket,
        };
        sleep(Duration::from_millis(5100)).await;
        assert!(matches!(pending.await, Err(ClientError::Timeout)));
    }

    #[tokio::test]
    async fn queued_authentication_cannot_extend_the_cap_or_start_a_mutation() {
        let (_dir, listener, client) = fixture().await;
        let deadline = Instant::now() + Duration::from_secs(300);
        let mut pending = std::pin::pin!(client.request_until(pause(), deadline));
        let mut socket = tokio::select! {
            result = &mut pending => panic!("unexpected early result {result:?}"),
            socket = accept(&listener) => socket,
        };
        sleep(Duration::from_millis(5100)).await;
        assert!(matches!(
            timeout(Duration::from_secs(1), pending).await,
            Ok(Err(RequestError::BeforeSend(ClientError::Timeout)))
        ));
        assert!(
            matches!(read_frame::<_,ClientFrameV1>(&mut socket).await, Err(FrameError::Io(e)) if e.kind()==std::io::ErrorKind::UnexpectedEof)
        );
    }

    #[tokio::test]
    async fn authentication_is_bounded_even_for_long_running_requests() {
        let (_dir, listener, client) = fixture().await;
        let peer = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let _: ClientFrameV1 = read_frame(&mut socket).await.unwrap();
            // The client must time out without ever dispatching a request.
            assert!(
                matches!(read_frame::<_,ClientFrameV1>(&mut socket).await, Err(FrameError::Io(e)) if e.kind()==std::io::ErrorKind::UnexpectedEof)
            );
        });
        let result = timeout(
            Duration::from_secs(8),
            client.request_until(pause(), Instant::now() + Duration::from_secs(300)),
        )
        .await
        .unwrap();
        assert!(matches!(
            result,
            Err(RequestError::BeforeSend(ClientError::Timeout))
        ));
        peer.await.unwrap();
    }

    #[tokio::test]
    async fn oversized_request_never_starts_a_frame() {
        let (_dir, listener, client) = fixture().await;
        let peer = tokio::spawn(async move {
            let mut socket = accept(&listener).await;
            assert!(
                matches!(read_frame::<_,ClientFrameV1>(&mut socket).await, Err(FrameError::Io(e)) if e.kind()==std::io::ErrorKind::UnexpectedEof)
            );
        });
        let mut req = pause();
        req.request_id = RequestId("x".repeat(MAX_FRAME_SIZE));
        assert!(matches!(
            client
                .request_until(req, Instant::now() + Duration::from_secs(5))
                .await,
            Err(RequestError::BeforeSend(ClientError::Transport(
                FrameError::InvalidLength(_)
            )))
        ));
        peer.await.unwrap();
    }

    #[tokio::test]
    async fn slow_preview_can_exceed_five_seconds_after_authentication() {
        let (_dir, listener, client) = fixture().await;
        let peer = tokio::spawn(async move {
            let mut socket = accept(&listener).await;
            let req = request(&mut socket).await;
            sleep(Duration::from_millis(5100)).await;
            write_frame(
                &mut socket,
                &ServerFrameV1::Response(ResponseV1 {
                    version: VERSION,
                    request_id: req.request_id,
                    result: Ok(CommandResultV1::Enrollment(serde_json::json!({}))),
                }),
            )
            .await
            .unwrap();
        });
        let preview = RequestV1 {
            command: CommandV1::PreviewEnrollment {
                config: serde_json::json!({}),
            },
            idempotency_key: None,
            ..pause()
        };
        let response = client
            .request_until(preview, Instant::now() + Duration::from_secs(10))
            .await
            .unwrap();
        assert!(matches!(
            response.result,
            Ok(CommandResultV1::Enrollment(_))
        ));
        peer.await.unwrap();
    }
}
