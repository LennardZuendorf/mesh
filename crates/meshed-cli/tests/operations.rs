mod peer;
use peer::Peer;
use serde_json::json;
const OP: &str = "0123456789abcdef0123456789abcdef";
#[tokio::test]
async fn pause_disambiguates_rejection_from_uncertain_submission() {
    for (mode, exit) in [
        ("lost", 6),
        ("internal", 6),
        ("idempotency_conflict", 5),
        ("unauthorized", 4),
        ("capacity", 5),
        ("wrong", 6),
        ("mismatch", 6),
    ] {
        let peer = Peer::new();
        let child = peer.run(&["repo", "pause", "notes", "--key=--help"]);
        let mut req = peer.request().await;
        assert_eq!(req.command(), json!({"pause":{"repo_id":"notes"}}));
        assert_eq!(req.frame.idempotency_key.as_ref().unwrap().0, "--help");
        match mode {
            "lost" => (),
            "wrong" => req.ok(json!({"repositories":[]})).await,
            "mismatch" => {
                req.frame.request_id.0 = "other".into();
                req.ok(json!({"operation":{"operation_id":OP,"state":"succeeded","result":{"revision":2}}})).await
            }
            other => req.respond(json!({"Err":other})).await,
        }
        drop(req);
        let v = Peer::finish(child, exit).await;
        assert_eq!(v["kind"], "error");
        assert_eq!(v["error"]["key"], "--help");
        assert!(v["error"]["operation_id"].is_null());
    }
}
#[tokio::test]
async fn operation_exit_codes_and_outcomes() {
    for (state, outcome, exit) in [
        ("succeeded", "published", 0),
        ("running", "", 7),
        ("pending", "", 7),
        ("failed", "partial", 1),
        ("blocked", "blocked", 5),
        ("failed", "skipped", 1),
    ] {
        let peer = Peer::new();
        let child = peer.run(&["operation", "show", OP]);
        let mut req = peer.request().await;
        assert_eq!(req.command(), json!({"get_operation":{"operation_id":OP}}));
        let result = (!outcome.is_empty()).then(|| json!({"outcome":outcome}));
        req.ok(json!({"operation":{"operation_id":OP,"state":state,"result":result}}))
            .await;
        let v = Peer::finish(child, exit).await;
        assert_eq!(v["data"]["state"], state);
        assert_eq!(v["data"]["outcome"], json!(result)["outcome"]);
    }
}

#[tokio::test]
async fn wait_only_polls_known_id() {
    let peer = Peer::new();
    let child = peer.run(&["repo", "pause", "notes", "--key=key", "--wait"]);
    let mut req = peer.request().await;
    req.ok(json!({"operation":{"operation_id":OP,"state":"pending","result":null}}))
        .await;
    let mut next = peer.request().await;
    assert_ne!(req.frame.request_id, next.frame.request_id);
    assert!(next.frame.idempotency_key.is_none());
    assert_eq!(next.command(), json!({"get_operation":{"operation_id":OP}}));
    next.ok(
        json!({"operation":{"operation_id":OP,"state":"succeeded","result":{"revision":u64::MAX}}}),
    )
    .await;
    assert_eq!(
        Peer::finish(child, 0).await["data"]["revision"],
        u64::MAX.to_string()
    );
}

#[tokio::test]
async fn corrupted_or_uncorrelated_pause_never_grants_success() {
    for mode in [
        "uncorrelated",
        "corrupt",
        "bad_id",
        "bad_revision",
        "wrong_outcome",
    ] {
        let peer = Peer::new();
        let child = peer.run(&["repo", "pause", "notes", "--key=retry"]);
        let mut req = peer.request().await;
        match mode {
            "uncorrelated" => meshed_protocol::write_frame(&mut req.stream, &json!({"error":"unauthorized"})).await.unwrap(),
            "corrupt" => meshed_protocol::write_frame(&mut req.stream, &json!("hidden")).await.unwrap(),
            "bad_id" => req.ok(json!({"operation":{"operation_id":"hidden","state":"succeeded","result":{"revision":2}}})).await,
            "bad_revision" => req.ok(json!({"operation":{"operation_id":OP,"state":"succeeded","result":{"revision":"hidden"}}})).await,
            _ => req.ok(json!({"operation":{"operation_id":OP,"state":"succeeded","result":{"outcome":"skipped"}}})).await,
        }
        let v = Peer::finish(child, 6).await;
        assert_eq!(v["error"]["code"], "submission_unknown");
        assert_eq!(v["error"]["key"], "retry");
        let known = matches!(mode, "bad_revision" | "wrong_outcome").then_some(OP);
        assert_eq!(v["error"]["operation_id"], json!(known), "{mode}");
        assert!(!v.to_string().contains("hidden"));
    }
}

#[tokio::test]
async fn pause_timeout_preserves_only_known_identity() {
    for accepted in [false, true] {
        let peer = Peer::new();
        let child = peer.run(&[
            "repo",
            "pause",
            "notes",
            "--key=retry",
            "--wait",
            "--timeout",
            "1",
        ]);
        let mut req = peer.request().await;
        let _poll = if accepted {
            req.ok(json!({"operation":{"operation_id":OP,"state":"running","result":null}}))
                .await;
            Some(peer.request().await)
        } else {
            None
        };
        let v = Peer::finish(child, 6).await;
        assert_eq!(
            v["error"]["code"],
            if accepted {
                "wait_timeout"
            } else {
                "submission_unknown"
            }
        );
        assert_eq!(v["error"]["key"], "retry");
        assert_eq!(
            v["error"]["operation_id"],
            accepted.then_some(OP).map_or(json!(null), |id| json!(id))
        );
    }
}

#[tokio::test]
async fn reads_require_exact_receipt_and_distinguish_rejection() {
    for (mode, exit) in [("wrong_id", 4), ("invalid_request", 5), ("unauthorized", 4)] {
        let peer = Peer::new();
        let child = peer.run(&["operation", "show", OP]);
        let mut req = peer.request().await;
        match mode {
            "wrong_id" => req.ok(json!({"operation":{"operation_id":"f".repeat(32),"state":"running","result":null}})).await,
            _ => req.respond(json!({"Err":mode})).await,
        }
        let v = Peer::finish(child, exit).await;
        assert_eq!(v["error"]["operation_id"], OP);
        assert!(v["error"]["key"].is_null());
    }
}

#[tokio::test]
async fn blocked_failed_and_recovered_receipts_keep_safe_details() {
    for (state, result, expected_reason, exit) in [
        ("blocked", json!({"reason":"busy"}), json!("busy"), 5),
        (
            "blocked",
            json!({"reason":"stale_revision"}),
            json!("stale_revision"),
            5,
        ),
        (
            "blocked",
            json!({"reason":"unavailable"}),
            json!("unavailable"),
            5,
        ),
        (
            "blocked",
            json!({"reason":"preview unavailable"}),
            json!("preview_unavailable"),
            5,
        ),
        (
            "blocked",
            json!({"reason":"interrupted; inspection required"}),
            json!("inspection_required"),
            5,
        ),
        (
            "failed",
            json!({"reason":"interrupted before execution"}),
            json!("interrupted_before_execution"),
            1,
        ),
        (
            "succeeded",
            json!({"revision":8,"published":true,"recovered":true}),
            json!(null),
            0,
        ),
        (
            "failed",
            json!({"revision":7,"published":false,"recovered":true}),
            json!(null),
            1,
        ),
    ] {
        let peer = Peer::new();
        let child = peer.run(&["operation", "wait", OP]);
        let mut req = peer.request().await;
        req.ok(json!({"operation":{"operation_id":OP,"state":state,"result":result}}))
            .await;
        let v = Peer::finish(child, exit).await;
        assert_eq!(v["kind"], "operation");
        assert_eq!(v["data"]["reason"], expected_reason);
        assert_eq!(v["data"]["recovered"], result["recovered"]);
        assert_eq!(v["data"]["published"], result["published"]);
        assert!(v["error"].is_null());
    }
}

#[tokio::test]
async fn termination_while_waiting_preserves_the_receipt() {
    let peer = Peer::new();
    let child = peer.run(&["repo", "pause", "notes", "--key=retry", "--wait"]);
    let mut req = peer.request().await;
    req.ok(json!({"operation":{"operation_id":OP,"state":"running","result":null}}))
        .await;
    let _poll = peer.request().await;
    // The test owns this live process and has not reaped its PID.
    assert_eq!(
        unsafe { libc::kill(child.id().unwrap() as libc::pid_t, libc::SIGTERM) },
        0
    );
    let v = Peer::finish(child, 143).await;
    assert_eq!(v["error"]["operation_id"], OP);
    assert_eq!(v["error"]["key"], "retry");
}

#[tokio::test]
async fn expiration_before_authentication_cannot_submit_a_pause() {
    // Listen without accepting the authentication probe.
    let peer = Peer::new();
    let child = peer.run(&[
        "repo",
        "pause",
        "notes",
        "--key=retry",
        "--wait",
        "--timeout",
        "1",
    ]);
    let v = Peer::finish(child, 3).await;
    assert_eq!(v["error"]["code"], "unavailable");
    assert_eq!(v["error"]["key"], "retry");
    assert!(v["error"]["operation_id"].is_null());
}

#[tokio::test]
async fn operation_wait_backs_off_and_preserves_partial_outcome() {
    use std::time::{Duration, Instant};
    let peer = Peer::new();
    let child = peer.run(&["operation", "wait", OP]);
    let mut req = peer.request().await;
    for (state, minimum_ms) in [("pending", 250), ("running", 500)] {
        let start = Instant::now();
        req.ok(json!({"operation":{"operation_id":OP,"state":state,"result":null}}))
            .await;
        let next = peer.request().await;
        assert!(start.elapsed() >= Duration::from_millis(minimum_ms));
        assert_ne!(req.frame.request_id, next.frame.request_id);
        assert!(next.frame.idempotency_key.is_none());
        assert_eq!(next.command(), json!({"get_operation":{"operation_id":OP}}));
        req = next;
    }
    req.ok(
        json!({"operation":{"operation_id":OP,"state":"failed","result":{"outcome":"partial"}}}),
    )
    .await;
    let v = Peer::finish(child, 1).await;
    assert_eq!(
        v["data"],
        json!({
            "operation_id":OP, "state":"failed", "outcome":"partial", "reason":null,
            "revision":null, "recovered":null, "published":null,
        })
    );
}

#[tokio::test]
async fn operation_wait_budget_includes_authentication() {
    let peer = Peer::new();
    let child = peer.run(&["operation", "wait", OP, "--timeout", "1"]);
    let v = Peer::finish(child, 6).await;
    assert_eq!(v["error"]["code"], "wait_timeout");
    assert_eq!(v["error"]["operation_id"], OP);
}

#[tokio::test]
async fn pause_returns_admission_without_claiming_delivery() {
    let peer = Peer::new();
    let child = peer.run(&["repo", "pause", "notes", "--key=retry"]);
    let mut req = peer.request().await;
    req.ok(json!({"operation":{"operation_id":OP,"state":"pending","result":null}}))
        .await;
    let v = Peer::finish(child, 7).await;
    assert_eq!(v["data"]["operation_id"], OP);
    assert_eq!(v["data"]["state"], "pending");
    assert!(v["data"]["published"].is_null());
}

#[tokio::test]
async fn inconsistent_pause_receipts_are_uncertain_but_keep_the_id() {
    for (state, result) in [
        ("succeeded", json!({"revision":2,"reason":"busy"})),
        ("succeeded", json!({"revision":2,"outcome":"published"})),
        ("succeeded", json!({"revision":2,"recovered":true})),
        ("succeeded", json!({"revision":2,"published":true})),
        (
            "succeeded",
            json!({"revision":2,"published":false,"recovered":true}),
        ),
        (
            "succeeded",
            json!({"revision":2,"published":true,"recovered":false}),
        ),
        ("succeeded", json!({"outcome":"published"})),
        ("pending", json!({"reason":"busy"})),
        ("running", json!({"revision":2})),
        ("blocked", json!({"revision":2,"reason":"busy"})),
        ("failed", json!({"revision":2})),
    ] {
        let peer = Peer::new();
        let child = peer.run(&["repo", "pause", "notes", "--key=retry"]);
        let mut req = peer.request().await;
        req.ok(json!({"operation":{"operation_id":OP,"state":state,"result":result}}))
            .await;
        let v = Peer::finish(child, 6).await;
        assert_eq!(v["error"]["code"], "submission_unknown");
        assert_eq!(v["error"]["key"], "retry");
        assert_eq!(v["error"]["operation_id"], OP);
    }
}

#[tokio::test]
async fn operation_show_rejects_mixed_details_and_redacts_unknown_reasons() {
    for (state, result, exit) in [
        (
            "succeeded",
            json!({"outcome":"published","reason":"busy"}),
            4,
        ),
        ("succeeded", json!({"revision":2,"reason":"busy"}), 4),
        ("failed", json!({"outcome":"partial","revision":2}), 4),
        ("blocked", json!({"reason":"hidden","debug":"hidden"}), 5),
    ] {
        let peer = Peer::new();
        let child = peer.run(&["operation", "show", OP]);
        let mut req = peer.request().await;
        req.ok(json!({"operation":{"operation_id":OP,"state":state,"result":result}}))
            .await;
        let v = Peer::finish(child, exit).await;
        assert!(!v.to_string().contains("hidden"));
        assert!(v["data"]["reason"].is_null());
    }
}
