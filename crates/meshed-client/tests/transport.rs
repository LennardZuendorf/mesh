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
