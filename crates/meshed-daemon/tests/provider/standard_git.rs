use super::*;

#[test]
fn credential_scope_requires_exact_host_and_repository() {
    let location = Location {
        url: "https://github.com/example/notes.git".into(),
    };
    let valid = "protocol=https\nhost=github.com\npath=example/notes.git\n\n";
    assert!(exact_request(valid, &location).is_ok());
    for r in [
        valid.replace("github.com", "example.test"),
        valid.replace("notes", "other"),
        valid.replace("protocol=https", "protocol=http"),
        valid.replace("host=", "host=github.com\nhost="),
    ] {
        assert!(exact_request(&r, &location).is_err());
    }
}
