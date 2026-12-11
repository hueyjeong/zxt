// 시험용 가짜 `op`다. 인자를 `events`에 남기고 `mode` 파일로 실패를 흉내 낸다.
use std::{env, fs::OpenOptions, io::Write, path::PathBuf, process::exit};

const VAULT: &str = "abcdefghijklmnopqrstuvwxy0";
const ITEM: &str = "0123456789abcdefghijklmn";

fn main() {
    let home = PathBuf::from(env::current_exe().unwrap()).parent().unwrap().to_owned();
    let args: Vec<String> = env::args().skip(1).collect();
    let mode = std::fs::read_to_string(home.join("mode")).unwrap_or_default();
    let mut events = OpenOptions::new().create(true).append(true).open(home.join("events")).unwrap();
    writeln!(events, "{}", args.join(" ")).unwrap();
    if env::vars().any(|(key, _)| key.starts_with("OP_")) {
        writeln!(events, "op-env-leak").unwrap();
    }
    if mode == "signed-out" {
        eprintln!("[ERROR] 2026/12/11 00:00:00 You are not currently signed in. Please run `op signin --help` for instructions");
        exit(1);
    }
    if mode == "unknown" {
        eprintln!("[ERROR] 2026/12/11 00:00:00 something unexpected: only-a-fixture-password");
        exit(6);
    }
    let command: Vec<&str> = args.iter().map(String::as_str).collect();
    match command[..] {
        ["item", "list", ..] if mode == "empty-output" => {}
        ["item", "list", ..] if mode == "empty-array" => print!("[]"),
        ["item", "list", ..] if mode == "other-fields" => print!(r#"[{{"uuid":"x","overview":{{"title":"fixture server"}}}}]"#),
        ["item", "list", ..] if mode == "not-json" => print!("fixture server"),
        ["item", "list", "--categories", "Login", "--format", "json"] => print!(
            r#"[{{"id":"{ITEM}mn","title":"fixture server","version":1,"vault":{{"id":"{VAULT}","name":"Private"}},"category":"LOGIN","additional_information":"deploy","urls":[{{"href":"ssh://dev.example.test"}}]}},
{{"id":"bad-id","title":"fixture note","vault":{{"id":"{VAULT}"}},"category":"LOGIN"}},
{{"title":"fixture note 2","category":"LOGIN"}}]"#
        ),
        ["read", "--no-newline", reference] if reference == format!("op://{VAULT}/{ITEM}mn/password") => {
            print!("{}", if mode == "multiline" { "only-a-fixture\npassword" } else { "only-a-fixture-password" });
        }
        _ => {
            eprintln!("[ERROR] 2026/12/11 00:00:00 \"x\" isn't an item. Specify the item with its UUID, name, or domain.");
            exit(1);
        }
    }
}
