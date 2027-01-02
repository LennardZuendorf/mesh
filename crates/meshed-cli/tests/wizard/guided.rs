use super::*;
use clap::Parser;

#[derive(Parser)]
struct Cli {
    #[command(flatten)]
    setup: GithubSetup,
}

#[tokio::test]
async fn guided_answers_build_a_preview_and_can_cancel_before_login() {
    let digest = "a".repeat(64);
    for (answers, create) in [
        (vec!["acme", "app", "41", "19", &digest, "yes"], true),
        (
            vec!["acme", "container", "session", &digest, "27", "no"],
            false,
        ),
    ] {
        let wizard = Cli::parse_from(["setup", "archive"]).setup;
        let mut answers = answers.into_iter();
        let result = wizard
            .guided(|_| answers.next().map(String::from).ok_or("cancelled"))
            .unwrap();
        assert_eq!(answers.next(), None);
        let CommandV1::Backup(BackupCommand::Preview(Change::Profile(profile))) =
            result.command(&mut None).await.unwrap()
        else {
            panic!()
        };
        let Transport::Isolated { grant } = profile.transport else {
            panic!()
        };
        assert_eq!(profile.owner, "acme");
        assert_eq!(grant.create, create);
        assert!(matches!(grant.git, GitIdentity::GithubHttps));
        assert_eq!(
            matches!(grant.api, Some(GithubAuthority::App { .. })),
            create
        );
    }
    let wizard = Cli::parse_from(["setup", "archive"]).setup;
    let mut answers = ["acme", "container", "login"].into_iter();
    assert!(
        wizard
            .guided(|_| answers.next().map(String::from).ok_or("cancelled"))
            .is_err()
    );
}

#[tokio::test]
async fn guided_ssh_preserves_api_authority_and_transport_pins() {
    let key = "a".repeat(64);
    let hosts = "b".repeat(64);
    let mut answers = ["acme", "ssh", &key, &hosts, "17", "18", &key, "no"].into_iter();
    let wizard = Cli::parse_from(["setup", "archive", "--host", "example.ghe.com"])
        .setup
        .guided(|_| answers.next().map(String::from).ok_or("cancelled"))
        .unwrap();
    let CommandV1::Backup(BackupCommand::Preview(Change::Profile(profile))) =
        wizard.command(&mut None).await.unwrap()
    else {
        panic!()
    };
    drop(answers);
    assert_eq!(profile.host, "example.ghe.com");
    let Transport::Isolated { grant } = profile.transport else {
        panic!()
    };
    assert_eq!(
        grant.git,
        GitIdentity::Ssh {
            key_id: key,
            host_key: hosts
        }
    );
    assert!(matches!(
        grant.api,
        Some(GithubAuthority::App {
            installation_id: 18,
            ..
        })
    ));
}
