use super::*;

fn fixture_sso() -> DirectSsoConfig {
    DirectSsoConfig {
        account: "123456789012".into(), role: "Fixture".into(), region: "us-east-1".into(),
        start_url: "https://example.invalid/start".into(), session: None, scopes: None,
    }
}

pub(super) fn fixture_cli() -> AwsCli {
    AwsCli(Arc::from(std::env::current_exe().unwrap()), true)
}

pub(super) const EXPORT: &str = r#"{"Version":1,"AccessKeyId":"fixture-key","SecretAccessKey":"fixture-secret","SessionToken":"fixture-token","Expiration":"2099-01-01T00:00:00Z"}"#;

pub(super) fn fixture_credentials() -> Arc<Credentials> {
    Arc::new(Credentials::parse(response(0, EXPORT, "")).unwrap())
}

fn response(exit_code: i32, stdout: &str, stderr: &str) -> Captured {
    Captured {
        exit_code: Some(exit_code),
        stdout: stdout.as_bytes().to_vec(),
        stderr: stderr.as_bytes().to_vec(),
    }
}

#[test]
fn configured_region_distinguishes_unset_profile_and_failure() {
    let rows = [
        (
            0,
            "ap-northeast-2\r\n",
            "",
            Ok(Some("ap-northeast-2".to_owned())),
        ),
        (1, "", "", Ok(None)),
        (
            1,
            "",
            "Warning: Unable to record CLI history. Check file permissions for ./.\r\n",
            Ok(None),
        ),
        (
            1,
            "",
            "unrelated failure",
            Err(CliError::CommandFailed { exit_code: Some(1) }),
        ),
        (
            255,
            "",
            "The config profile (missing) could not be found",
            Err(CliError::ProfileNotFound),
        ),
        (0, "https://invalid", "", Err(CliError::InvalidRegion)),
        (0, "", "", Err(CliError::InvalidRegion)),
        (
            255,
            "",
            "",
            Err(CliError::CommandFailed {
                exit_code: Some(255),
            }),
        ),
    ];
    for (exit, stdout, stderr, expected) in rows {
        assert_eq!(parse_region(response(exit, stdout, stderr)), expected);
    }
}

#[test]
fn online_list_only_accepts_complete_inventory() {
    use CliError::*;
    let scope = Scope::new("team".into(), "us-west-2".into()).unwrap();
    let rows: &[(i32, &str, &str, Result<&[&str], CliError>)] = &[
        (0, r#"{"InstanceInformationList":[]}"#, "", Ok(&[])),
        (
            0,
            r#"{"InstanceInformationList":[{"InstanceId":"mi-0123456789abcdef0","PingStatus":"Online","Name":"display name"},{"InstanceId":"i-34567890","PingStatus":"ConnectionLost"}]}"#,
            "",
            Ok(&["mi-0123456789abcdef0"]),
        ),
        (
            0,
            r#"{"InstanceInformationList":[{"InstanceId":"i-34567890","PingStatus":"Inactive"}]}"#,
            "",
            Ok(&[]),
        ),
        (0, "", "", Err(InvalidResponse)),
        (0, "{}", "", Err(InvalidResponse)),
        (
            0,
            r#"{"InstanceInformationList":[{"InstanceId":"i-34567890"}]}"#,
            "",
            Err(InvalidResponse),
        ),
        (
            0,
            r#"{"InstanceInformationList":[{"Name":"i-34567890","PingStatus":"Online"}]}"#,
            "",
            Err(InvalidResponse),
        ),
        (
            0,
            r#"{"InstanceInformationList":[{"InstanceId":"not-an-id","PingStatus":"Online"}]}"#,
            "",
            Err(InvalidResponse),
        ),
        (
            0,
            r#"{"InstanceInformationList":[],"NextToken":"opaque"}"#,
            "",
            Err(InvalidResponse),
        ),
        (
            254,
            r#"{"InstanceInformationList":[]}"#,
            "An error occurred (AccessDeniedException) when calling DescribeInstanceInformation operation: denied",
            Err(AccessDenied),
        ),
        (
            255,
            "",
            "Error when retrieving token from sso: Token has expired and refresh failed",
            Err(SsoLoginRequired),
        ),
        (
            255,
            "",
            "unexpected",
            Err(CommandFailed {
                exit_code: Some(255),
            }),
        ),
    ];
    for (exit, stdout, stderr, expected) in rows {
        let result = fixture_cli().parse_online_nodes(
            &scope,
            Arc::from("fixture-owner"),
            None,
            fixture_credentials(),
            response(*exit, stdout, stderr),
        );
        match expected {
            Ok(ids) => {
                let nodes = result.unwrap();
                assert_eq!(
                    nodes
                        .iter()
                        .map(OnlineNode::instance_id)
                        .collect::<Vec<_>>(),
                    *ids
                );
                assert!(nodes.iter().all(|node| node.scope == scope));
            }
            Err(error) => assert_eq!(result.err(), Some(*error)),
        }
    }
}

#[test]
fn discovery_commands_use_literal_arguments_and_never_fallback() {
    let profile = "team & admin";
    let scope = Scope::new(profile.into(), "us-west-2".into()).unwrap();
    let cli = fixture_cli();
    for (spec, expected) in [
        (cli.profiles_command(), vec!["configure", "list-profiles"]),
        (
            cli.region_command(profile),
            vec!["configure", "get", "region", "--profile", profile],
        ),
        (
            cli.nodes_command(&scope),
            vec![
                "ssm",
                "describe-instance-information",
                "--region",
                "us-west-2",
                "--output",
                "json",
            ],
        ),
        (
            cli.login_command(&scope, &ProfileAuth::Sso(fixture_sso())).unwrap(),
            vec!["sso", "login", "--profile", profile],
        ),
        (
            cli.login_command(&scope, &ProfileAuth::Login(profile::LoginConfig {
                session: "arn:aws:iam::123456789012:root".into(), region: None,
            })).unwrap(),
            vec!["login", "--profile", profile, "--region", "us-west-2"],
        ),
        (
            cli.login_command(&scope, &ProfileAuth::Login(profile::LoginConfig {
                session: "arn:aws:iam::123456789012:root".into(), region: Some("ap-northeast-1".into()),
            })).unwrap(),
            vec!["login", "--profile", profile, "--region", "ap-northeast-1"],
        ),
    ] {
        assert_eq!(spec.program(), cli.0.as_ref());
        assert_eq!(
            spec.args(),
            [expected, vec!["--no-cli-pager", "--no-cli-auto-prompt"]].concat()
        );
    }
    for error in [
        CliError::AccessDenied,
        CliError::CredentialsExpired,
        CliError::CommandFailed {
            exit_code: Some(255),
        },
    ] {
        assert_eq!(
            cli.relogin_command(&scope, error).err(),
            Some(CliError::SsoLoginNotApplicable)
        );
    }
    let plugin = CommandSpec::version(Tool::Plugin, cli.0.clone());
    assert_eq!(plugin.program(), cli.0.as_ref());
    assert_eq!(plugin.args(), ["--version"]);
    assert_eq!(
        Scope::new("--debug".into(), "us-west-2".into()).err(),
        Some(CliError::InvalidProfile)
    );
    assert_eq!(
        Scope::new(profile.into(), "other.example".into()).err(),
        Some(CliError::InvalidRegion)
    );
}

#[tokio::test]
async fn aws_login_refresh_lock_is_per_session_and_cancellable() {
    let auth = |arn: &str| ProfileAuth::Login(profile::LoginConfig { session: arn.into(), region: None });
    let first = auth("arn:aws:iam::111111111111:user/lock-fixture");
    let cancel = CancellationToken::new();
    let held = export_home(&first, &cancel).await.unwrap();
    // 다른 login_session은 기다리지 않는다.
    let other = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        export_home(&auth("arn:aws:iam::222222222222:user/lock-fixture"), &cancel),
    )
    .await
    .expect("다른 세션은 막히지 않는다");
    assert!(other.is_ok());
    // 같은 세션은 기다리고, 기다리는 중의 취소는 바로 반영된다.
    let waiting = CancellationToken::new();
    let pending = tokio::spawn({
        let first = first.clone();
        let waiting = waiting.clone();
        async move { export_home(&first, &waiting).await.map(drop) }
    });
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert!(!pending.is_finished());
    waiting.cancel();
    assert_eq!(pending.await.unwrap(), Err(CliError::Cancelled));
    // 홈을 버리면 같은 세션의 다음 내보내기가 진행된다.
    drop(held);
    assert!(tokio::time::timeout(std::time::Duration::from_secs(5), export_home(&first, &cancel)).await.unwrap().is_ok());
}

fn named_nodes(stdout: &str) -> Vec<OnlineNode> {
    let scope = Scope::new("team".into(), "us-west-2".into()).unwrap();
    fixture_cli()
        .parse_online_nodes(&scope, Arc::from("fixture-owner"), None, fixture_credentials(), response(0, stdout, ""))
        .unwrap()
}

fn labels(nodes: &[OnlineNode]) -> Vec<(&str, Option<&str>, Option<&str>, Option<&str>)> {
    nodes.iter().map(|node| (node.instance_id(), node.name(), node.ip(), node.platform())).collect()
}

const NAMED_INVENTORY: &str = r#"{"InstanceInformationList":[
    {"InstanceId":"i-0123456789abcdef0","PingStatus":"Online","ComputerName":"ip-10-0-0-5.ec2.internal","IPAddress":"10.0.0.5","PlatformName":"Amazon Linux"},
    {"InstanceId":"i-34567890","PingStatus":"Online","ComputerName":"WIN-FIXTURE","IPAddress":"10.0.0.6","PlatformName":"Microsoft Windows Server 2022 Datacenter","Name":""}
]}"#;

#[test]
fn online_list_reads_host_name_address_and_platform() {
    assert_eq!(labels(&named_nodes(NAMED_INVENTORY)), [
        ("i-0123456789abcdef0", Some("ip-10-0-0-5.ec2.internal"), Some("10.0.0.5"), Some("Amazon Linux")),
        ("i-34567890", Some("WIN-FIXTURE"), Some("10.0.0.6"), Some("Microsoft Windows Server 2022 Datacenter")),
    ]);
}

#[test]
fn ec2_name_tags_replace_host_names_in_batches() {
    let mut nodes = named_nodes(NAMED_INVENTORY);
    let tags = r#"{"Reservations":[{"Instances":[
        {"InstanceId":"i-0123456789abcdef0","Tags":[{"Key":"env","Value":"prod"},{"Key":"Name","Value":"web"}]},
        {"InstanceId":"i-34567890","Tags":[{"Key":"Name","Value":""}]}
    ]}]}"#;
    assert_eq!(merge_name_tags(&mut nodes, Ok(response(0, tags, ""))), Ok(()));
    assert_eq!(nodes[0].name(), Some("web"));
    assert_eq!(nodes[1].name(), Some("WIN-FIXTURE"));
    let ids: Vec<String> = (0..2).map(|index| format!("i-{index:08}")).collect();
    let spec = fixture_cli().instances_command(&nodes[0].scope, &ids);
    assert_eq!(spec.args(), [
        "ec2", "describe-instances", "--region", "us-west-2", "--output", "json",
        "--filters", "Name=instance-id,Values=i-00000000,i-00000001", "--no-cli-pager", "--no-cli-auto-prompt",
    ]);
    assert_eq!(TAG_LOOKUP_BATCH, 100);
}

#[test]
fn ec2_lookup_failure_keeps_host_names() {
    let mut nodes = named_nodes(NAMED_INVENTORY);
    let denied = "An error occurred (UnauthorizedOperation) when calling the DescribeInstances operation: denied";
    assert_eq!(merge_name_tags(&mut nodes, Ok(response(254, "", denied))), Err(CliError::AccessDenied));
    assert_eq!(merge_name_tags(&mut nodes, Err(CliError::TimedOut)), Err(CliError::TimedOut));
    assert_eq!(merge_name_tags(&mut nodes, Ok(response(0, "not json", ""))), Err(CliError::InvalidResponse));
    assert_eq!(nodes.iter().map(OnlineNode::name).collect::<Vec<_>>(), [Some("ip-10-0-0-5.ec2.internal"), Some("WIN-FIXTURE")]);
}

#[tokio::test]
async fn tag_lookup_uses_short_limit_and_keeps_names_when_ids_are_missing() {
    assert_eq!(TAG_LOOKUP_TIMEOUT, std::time::Duration::from_secs(10));
    // 세 번째 노드는 종료돼 EC2 응답에서 빠진다. 필터 조회는 이 경우에도 나머지 태그를 돌려준다.
    let mut nodes = named_nodes(r#"{"InstanceInformationList":[
        {"InstanceId":"i-0123456789abcdef0","PingStatus":"Online","ComputerName":"host-a"},
        {"InstanceId":"i-34567890","PingStatus":"Online","ComputerName":"host-b"},
        {"InstanceId":"i-0123456789abcdef9","PingStatus":"Online","ComputerName":"host-c"}
    ]}"#);
    let tags = r#"{"Reservations":[{"Instances":[{"InstanceId":"i-0123456789abcdef0","Tags":[{"Key":"Name","Value":"web"}]}]},
        {"Instances":[{"InstanceId":"i-34567890","Tags":[{"Key":"Name","Value":"batch"}]}]}]}"#;
    let mut calls = Vec::new();
    let result = fixture_cli().apply_name_tags_with(&mut nodes, |spec| {
        calls.push(spec.args()[6..8].to_vec());
        async move { Ok(response(0, tags, "")) }
    }).await;
    assert_eq!(result, Ok(()));
    assert_eq!(calls, [["--filters", "Name=instance-id,Values=i-0123456789abcdef0,i-34567890,i-0123456789abcdef9"]]);
    assert_eq!(nodes.iter().map(OnlineNode::name).collect::<Vec<_>>(), [Some("web"), Some("batch"), Some("host-c")]);
    // 짧은 한도를 넘긴 조회는 목록을 실패시키지 않고 호스트 이름을 남긴다. 취소만 그대로 전달한다.
    let mut nodes = named_nodes(NAMED_INVENTORY);
    let timed_out = fixture_cli().apply_name_tags_with(&mut nodes, |_| async { Err(CliError::TimedOut) }).await;
    assert_eq!(timed_out, Ok(()));
    assert_eq!(nodes[0].name(), Some("ip-10-0-0-5.ec2.internal"));
    let cancelled = fixture_cli().apply_name_tags_with(&mut nodes, |_| async { Err(CliError::Cancelled) }).await;
    assert_eq!(cancelled, Err(CliError::Cancelled));
}

#[test]
fn hybrid_nodes_use_activation_name() {
    let nodes = named_nodes(r#"{"InstanceInformationList":[
        {"InstanceId":"mi-0123456789abcdef0","PingStatus":"Online","Name":"rack-a","ComputerName":"host-a","IPAddress":"192.168.0.10","PlatformName":"Ubuntu"},
        {"InstanceId":"mi-0123456789abcdef1","PingStatus":"Online","ComputerName":"host-b"}
    ]}"#);
    assert_eq!(labels(&nodes), [
        ("mi-0123456789abcdef0", Some("rack-a"), Some("192.168.0.10"), Some("Ubuntu")),
        ("mi-0123456789abcdef1", Some("host-b"), None, None),
    ]);
}

#[test]
fn credentials_without_token_or_expiration_are_current_and_omit_the_token() {
    let exported = Credentials::parse(response(0, r#"{"Version":1,"AccessKeyId":"fixture-key","SecretAccessKey":"fixture-secret"}"#, "")).unwrap();
    assert_eq!(exported.require_current(), Ok(()));
    // 수명 정보가 없으면 갱신하지 않고, 세션 시작마다 새로 내보낸다.
    assert!(!exported.expires_within(std::time::Duration::from_secs(3600)));
    assert!(exported.expires_after(&fixture_credentials()));
    assert!(!fixture_credentials().expires_after(&exported));
    let mut environment = std::collections::HashMap::new();
    exported.env("us-west-2", |key, value| { environment.insert(key.to_owned(), value.to_os_string()); });
    assert_eq!(environment["AWS_ACCESS_KEY_ID"], "fixture-key");
    assert!(!environment.contains_key("AWS_SESSION_TOKEN"));
    // 빈 토큰도 같은 뜻이다. 공백이 섞인 토큰은 거부한다.
    let empty = Credentials::parse(response(0, r#"{"Version":1,"AccessKeyId":"k","SecretAccessKey":"s","SessionToken":""}"#, "")).unwrap();
    let mut environment = std::collections::HashMap::new();
    empty.env("us-west-2", |key, value| { environment.insert(key.to_owned(), value.to_os_string()); });
    assert!(!environment.contains_key("AWS_SESSION_TOKEN"));
    assert_eq!(
        Credentials::parse(response(0, r#"{"Version":1,"AccessKeyId":"k","SecretAccessKey":"s","SessionToken":"a b"}"#, "")).err(),
        Some(CliError::InvalidResponse)
    );
}

#[test]
fn start_compares_the_sts_account_with_the_tested_account() {
    let stdout = r#"{"InstanceInformationList":[{"InstanceId":"i-01234567","PingStatus":"Online"}]}"#;
    let scope = Scope::new("fixture".into(), "us-west-2".into()).unwrap();
    let nodes = fixture_cli()
        .parse_online_nodes(&scope, Arc::from("arn:aws:iam::123456789012:user/fixture"), None, fixture_credentials(), response(0, stdout, ""))
        .unwrap();
    assert_eq!(nodes[0].account_id(), "123456789012");
    assert_eq!(nodes[0].require_account(Some("123456789012")), Ok(()));
    assert_eq!(nodes[0].require_account(None), Ok(()));
    assert_eq!(nodes[0].require_account(Some("000000000000")), Err(CliError::CallerChanged));
}
