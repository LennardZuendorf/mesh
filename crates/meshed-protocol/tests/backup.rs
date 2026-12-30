use meshed_protocol::{ApiErrorV1, decode_request};
#[test]
fn old_clients_cannot_enroll_an_outbound_source() {
    let old=br#"{"version":1,"request_id":"me","command":{"backup":{"preview":{"add":{"path":"/folder","label":"Notes","exclusions":[],"destinations":[]}}}}}"#;
    assert_eq!(decode_request(old), Err(ApiErrorV1::UnsupportedCommand));
}
#[test]
fn accepts_only_typed_backup_commands() {
    let list = br#"{"version":1,"request_id":"me","command":{"backup":"list_profiles"}}"#;
    assert!(decode_request(list).is_ok());
    let unexpected=br#"{"version":1,"request_id":"me","command":{"backup":{"confirm":{"preview_id":"test","expected_revision":1,"history":false,"access":false,"token":"invalid"}}}}"#;
    assert_eq!(decode_request(unexpected), Err(ApiErrorV1::InvalidRequest));
}
