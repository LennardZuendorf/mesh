use meshed_protocol::{FrameError, read_frame, write_frame};
#[tokio::test]
async fn frame_has_big_endian_length_and_rejects_empty_and_oversized() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (mut a, mut b) = tokio::io::duplex(64);
    write_frame(&mut a, &"ok").await.unwrap();
    let mut bytes = [0; 8];
    b.read_exact(&mut bytes).await.unwrap();
    assert_eq!(&bytes, b"\0\0\0\x04\"ok\"");
    b.write_all(&[0, 0, 0, 0]).await.unwrap();
    assert!(matches!(
        read_frame::<_, String>(&mut a).await,
        Err(FrameError::InvalidLength(0))
    ));
    b.write_all(&(2_097_153_u32.to_be_bytes())).await.unwrap();
    assert!(matches!(
        read_frame::<_, String>(&mut a).await,
        Err(FrameError::InvalidLength(2_097_153))
    ));
}

#[test]
fn rejects_unknown_protocol_and_command_with_typed_errors() {
    use meshed_protocol::{ApiErrorV1, decode_request};
    let bad_version =
        br#"{"version":2,"request_id":"r","idempotency_key":null,"command":"status"}"#;
    assert_eq!(
        decode_request(bad_version),
        Err(ApiErrorV1::UnsupportedVersion)
    );
    let bad_command =
        br#"{"version":1,"request_id":"r","idempotency_key":null,"command":"future"}"#;
    assert_eq!(
        decode_request(bad_command),
        Err(ApiErrorV1::UnsupportedCommand)
    );
}

#[test]
fn relative_paths_decode_losslessly_and_reject_unsafe_components() {
    use meshed_protocol::RelativePath;
    assert_eq!(
        RelativePath::UnixBytes {
            base64: "Yf8vYg==".into()
        }
        .decode()
        .unwrap(),
        b"a\xff/b"
    );
    for path in ["/a", "a/../b", "a/./b", "a//b", "a\0b", ""] {
        assert!(
            RelativePath::Utf8 { path: path.into() }.decode().is_err(),
            "{path:?}"
        );
    }
}

#[tokio::test]
async fn wire_request_reports_unknown_command_with_correlation() {
    use meshed_protocol::{ApiErrorV1, RequestId, read_client_frame};
    use tokio::io::AsyncWriteExt;
    let (mut client, mut server) = tokio::io::duplex(256);
    let payload =
        br#"{"request":{"version":1,"request_id":"r","idempotency_key":null,"command":"future"}}"#;
    client.write_u32(payload.len() as u32).await.unwrap();
    client.write_all(payload).await.unwrap();
    let error = read_client_frame(&mut server).await.unwrap().unwrap_err();
    assert_eq!(error.request_id, Some(RequestId("r".into())));
    assert_eq!(error.error, ApiErrorV1::UnsupportedCommand);
}

#[test]
fn status_snapshot_sequence_roundtrips_with_later_failure_and_prior_verification() {
    use meshed_protocol::*;
    let status = StatusSnapshotV1 {
        sequence: 42,
        registry_revision: Revision(3),
        aggregate: AggregateStateV1::Partial,
        paused: false,
        current_operation: None,
        repositories: vec![RepositoryStatusV1 {
            backup: None,
            repository_id: RepoId("repo".into()),
            phase: RepositoryPhaseV1::Idle,
            state: AggregateStateV1::Partial,
            destinations: vec![DestinationStatusV1 {
                role: None,
                label: None,
                target_id: TargetId("target".into()),
                enabled: true,
                latest_result: DeliveryResultV1::Failed,
                reason: Some("push failed".into()),
                last_verified_at: Some("2026-10-28T00:00:00Z".into()),
                last_verified_sha: Some("abc123".into()),
                binding: TargetBindingV1 {
                    fingerprint: "digest".into(),
                },
            }],
        }],
    };
    let json = serde_json::to_string(&status).unwrap();
    let decoded: StatusSnapshotV1 = serde_json::from_str(&json).unwrap();
    assert_eq!(decoded, status);
    assert_eq!(decoded.sequence, 42);
    assert_eq!(
        decoded.repositories[0].destinations[0].latest_result,
        DeliveryResultV1::Failed
    );
    assert_eq!(
        decoded.repositories[0].destinations[0]
            .last_verified_at
            .as_deref(),
        Some("2026-10-28T00:00:00Z")
    );
}
#[test]
fn aggregate_state_v1_roundtrips() {
    use meshed_protocol::AggregateStateV1::*;
    for (state, text) in [
        (Unavailable, "unavailable"),
        (Blocked, "blocked"),
        (Running, "running"),
        (Paused, "paused"),
        (Partial, "partial"),
        (Pending, "pending"),
        (Synchronized, "synchronized"),
    ] {
        let encoded = serde_json::to_string(&state).unwrap();
        assert_eq!(encoded, format!("\"{text}\""));
        assert_eq!(
            serde_json::from_str::<meshed_protocol::AggregateStateV1>(&encoded).unwrap(),
            state
        );
    }
}
#[test]
fn operation_receipt_and_conflict_roundtrip() {
    use meshed_protocol::*;
    let receipt = ResponseV1 {
        version: 1,
        request_id: RequestId("r".into()),
        result: Ok(CommandResultV1::Operation(OperationSnapshot {
            operation_id: OperationId("op".into()),
            state: OperationState::Running,
            result: None,
        })),
    };
    let bytes = serde_json::to_vec(&receipt).unwrap();
    assert_eq!(
        serde_json::from_slice::<ResponseV1>(&bytes).unwrap(),
        receipt
    );
    let conflict = ResponseV1 {
        version: 1,
        request_id: RequestId("r".into()),
        result: Err(ApiErrorV1::IdempotencyConflict),
    };
    let bytes = serde_json::to_vec(&conflict).unwrap();
    assert_eq!(
        serde_json::from_slice::<ResponseV1>(&bytes).unwrap(),
        conflict
    );
}

#[tokio::test]
async fn rejects_ambiguous_and_duplicate_client_frames() {
    use meshed_protocol::{ApiErrorV1, read_client_frame};
    use tokio::io::AsyncWriteExt;
    for payload in [br#"{"request":{"version":1,"request_id":"r","idempotency_key":null,"command":"status"},"subscribe":{"after_sequence":null}}"#.as_slice(), br#"{"request":{"version":1,"request_id":"r","request_id":"x","idempotency_key":null,"command":"status"}}"#.as_slice()] {
        let (mut client, mut server) = tokio::io::duplex(512);
        client.write_u32(payload.len() as u32).await.unwrap(); client.write_all(payload).await.unwrap();
        match read_client_frame(&mut server).await { Ok(Err(e)) => assert_eq!(e.error, ApiErrorV1::InvalidRequest), Err(_) => (), other => panic!("accepted malformed frame: {other:?}") }
    }
}

#[tokio::test]
async fn rejects_unsupported_authentication_version() {
    use meshed_protocol::{ApiErrorV1, ClientFrameV1, SecretBytes, read_client_frame, write_frame};
    let (mut client, mut server) = tokio::io::duplex(256);
    write_frame(
        &mut client,
        &ClientFrameV1::Authenticate {
            version: 2,
            credential: SecretBytes(vec![1]),
        },
    )
    .await
    .unwrap();
    assert_eq!(
        read_client_frame(&mut server)
            .await
            .unwrap()
            .unwrap_err()
            .error,
        ApiErrorV1::UnsupportedVersion
    );
}

#[test]
fn identity_owner_command_survives_strict_request_decoding() {
    use meshed_protocol::{
        CommandV1, IdempotencyKey, RequestId, RequestV1, Revision, VERSION, decode_request,
    };
    for (command, key) in [
        (CommandV1::IdentityOwner { state: [3, 5] }, None),
        (
            CommandV1::ReserveIdentityOperation {
                state: [3, 5],
                revision: Revision(7),
                payload: "a".repeat(64),
            },
            Some(IdempotencyKey("identity-retry".into())),
        ),
    ] {
        let request = RequestV1 {
            version: VERSION,
            request_id: RequestId("identity-owner".into()),
            idempotency_key: key,
            command,
        };
        assert_eq!(
            decode_request(&serde_json::to_vec(&request).unwrap()),
            Ok(request)
        );
    }
}
