use meshed_core::{TargetId, source::*};
#[test]
fn the_same_review_applies_to_a_folder_and_an_enrolled_checkout_without_enabling_takeover() {
    let binding = |id: &str, role| Binding {
        id: TargetId(id.into()),
        revision: 1,
        profile: Some(ProfileRef {
            id: id.into(),
            revision: 1,
            generation: Some(2),
        }),
        role: Some(role),
        enabled: true,
        url: format!("https://example.test/owner/{id}.git"),
        target_ref: "refs/heads/main".into(),
        checkpoint_namespace: None,
        remote_id: Some(7),
        byte_limit: Some(100),
        consent_digest: Some([1; 32]),
    };
    for storage in [
        Storage::Private {
            existing_common_dir: None,
        },
        Storage::Existing {
            common_dir: Some("/fixture/.git".into()),
        },
    ] {
        let mut source = Source {
            id: "sample".into(),
            revision: 1,
            root: "/fixture".into(),
            storage,
            branch: "main".into(),
            groups: vec![],
            exclusions: vec![],
            paused: false,
            inbound_reviewed: true,
            bindings: vec![
                binding("copy", Role::Copy),
                binding("origin", Role::Primary),
            ],
        };
        assert_eq!(
            source.reviewed_targets().unwrap(),
            vec![TargetId("origin".into()), TargetId("copy".into())]
        );
        assert_eq!(
            source.sync_targets().is_ok(),
            matches!(source.storage, Storage::Private { .. })
        );
        source.bindings[0].target_ref = "refs/heads/main".into();
        source.branch = "mesh/device".into();
        assert!(source.reviewed_targets().is_ok());
        source.bindings[0].target_ref = "refs/heads/../other".into();
        assert!(source.reviewed_targets().is_err());
        source.bindings[0] = binding("origin", Role::Copy);
        assert!(source.reviewed_targets().is_err());
        source.bindings[0] = binding("copy", Role::Copy);
        source.bindings[0].profile.as_mut().unwrap().generation = None;
        assert!(source.reviewed_targets().is_err());
    }
}

#[test]
fn readback_distinguishes_a_missing_copy_from_a_conflicting_update() {
    let expected = "a".repeat(40);
    assert_eq!(
        readback(&expected, None, Some(&expected)),
        Readback::Verified
    );
    assert_eq!(readback(&expected, None, None), Readback::Unchanged);
    assert_eq!(
        readback(&expected, Some("old"), Some("other")),
        Readback::Diverged
    );
    assert_ne!(readback("", None, Some("")), Readback::Verified);
}

#[test]
fn reconciliation_uses_only_complete_ordered_inputs_and_preserves_a_missing_copy() {
    use meshed_core::sync::{Integration::*, admit_inputs, integration};
    let a = "1".repeat(40);
    let b = "2".repeat(40);
    let origin = ("origin", Some(a.as_str()));
    let mirror = ("mirror", Some(b.as_str()));
    let order = ["origin", "mirror"];
    for private in [true, false] {
        assert_eq!(
            admit_inputs(order, [origin, mirror], private),
            Some(vec![a.as_str(), b.as_str()])
        );
        assert!(admit_inputs(order, [origin], private).is_none());
        assert!(admit_inputs(order, [mirror, origin], private).is_none());
        assert!(admit_inputs(order, [origin, origin], private).is_none());
        assert_eq!(
            admit_inputs(order, [origin, ("mirror", None)], private).is_some(),
            private
        );
    }
    assert_eq!(integration(true, true), Incorporated);
    assert_eq!(integration(false, true), FastForward);
    assert_eq!(integration(false, false), Merge);
}
