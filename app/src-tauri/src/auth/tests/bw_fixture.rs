use std::{env, fs::OpenOptions, io::Write, path::PathBuf};

const ITEM: &str = "21eb36c3-234d-439d-9e1f-1d3cc5ba8125";
const SESSION: &str = "isolated-fixture-session";

fn main() {
    let home = PathBuf::from(env::current_exe().unwrap())
        .parent()
        .unwrap()
        .to_owned();
    let args: Vec<_> = env::args().skip(1).collect();
    assert_eq!(args[..2], ["--raw", "--nointeraction"]);
    let session = env::var("BW_SESSION").ok();
    let master = env::var("ZXT_BW_MASTER").ok();
    let mode = std::fs::read_to_string(home.join("mode")).unwrap_or_default();
    let mut events = OpenOptions::new()
        .create(true)
        .append(true)
        .open(home.join("events"))
        .unwrap();
    let command: Vec<&str> = args[2..].iter().map(String::as_str).collect();
    // 마스터 비밀번호 환경은 잠금 해제 자식에만 있어야 한다.
    if master.is_some() && command[0] != "unlock" {
        writeln!(events, "master-leak").unwrap();
    }
    match command[..] {
        ["status"] => {
            writeln!(events, "status").unwrap();
            match mode.as_str() {
                "locked" => print!("{{\"status\":\"locked\"}}"),
                "slow" => std::thread::sleep(std::time::Duration::from_secs(60)),
                "unauthenticated" => print!("{{\"status\":\"unauthenticated\"}}"),
                _ if session.is_none() => print!("{{\"status\":\"locked\"}}"),
                _ => print!("{{\"status\":\"unlocked\"}}"),
            }
        }
        ["unlock", "--passwordenv", "ZXT_BW_MASTER"] => {
            writeln!(events, "unlock {}", args.join(" ")).unwrap();
            assert!(session.is_none());
            if master.as_deref() != Some("fixture-master") {
                eprint!("Invalid master password.");
                std::process::exit(1);
            }
            print!("{SESSION}");
        }
        ["lock"] => {
            assert_eq!(session.as_deref(), Some(SESSION));
            if mode == "stuck-lock" {
                std::thread::sleep(std::time::Duration::from_secs(60));
            }
            writeln!(events, "lock").unwrap();
            print!("Your vault is locked.");
        }
        ["list", "items", "--search", query] => {
            assert_eq!(session.as_deref(), Some(SESSION));
            writeln!(events, "list {query}").unwrap();
            print!(
                r#"[{{"object":"item","id":"{ITEM}","type":1,"name":"fixture server","login":{{"username":"deploy","password":"only-a-fixture-password"}}}},
                {{"object":"item","id":"0b8e8a51-1111-4c7a-9d2e-111111111111","type":2,"name":"fixture note","login":null}},
                {{"object":"item","id":"not-a-uuid","type":1,"name":"fixture broken","login":{{"username":null,"password":"x"}}}}]"#
            );
        }
        ["get", "item", ITEM] => {
            assert_eq!(session.as_deref(), Some(SESSION));
            writeln!(events, "item").unwrap();
            print!(r#"{{"object":"item","id":"{ITEM}","type":1,"name":"fixture server","login":{{"username":"deploy","password":"only-a-fixture-password"}}}}"#);
        }
        ["get", "password", ITEM] => {
            assert_eq!(session.as_deref(), Some(SESSION));
            writeln!(events, "get").unwrap();
            if mode == "missing" {
                eprint!("Not found.");
                std::process::exit(1);
            }
            match std::fs::read_to_string(home.join("password")) {
                Ok(password) => print!("{}", password.trim_end()),
                Err(_) => print!("only-a-fixture-password"),
            }
        }
        _ => panic!("unexpected arguments: {command:?}"),
    }
}
