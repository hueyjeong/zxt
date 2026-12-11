//! 시험용 stdio MCP 서버다. `rustc`로 따로 빌드한다. 도구 `echo` 하나를 주고, 시작할 때 `FIXTURE_PIDS` 파일에 PID를 남긴다.
use std::io::{BufRead, Write};

fn field<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let start = line.find(&format!("\"{key}\":"))? + key.len() + 3;
    let rest = line[start..].trim_start();
    if let Some(quoted) = rest.strip_prefix('"') { return quoted.find('"').map(|end| &quoted[..end]); }
    rest.find([',', '}']).map(|end| rest[..end].trim())
}

fn main() {
    if let Ok(path) = std::env::var("FIXTURE_PIDS") {
        let mut file = std::fs::OpenOptions::new().create(true).append(true).open(path).unwrap();
        writeln!(file, "{}", std::process::id()).unwrap();
    }
    if std::env::var("FIXTURE_FAIL").is_ok() { std::process::exit(2); }
    // 응답하지 않는 서버다.
    if std::env::var("FIXTURE_HANG").is_ok() { loop { std::thread::sleep(std::time::Duration::from_secs(60)); } }
    let reply = std::env::var("FIXTURE_REPLY").ok();
    // `FIXTURE_TOOLS`(쉼표로 나눈 이름)가 있으면 그 도구들을 준다.
    let tools = std::env::var("FIXTURE_TOOLS").unwrap_or_else(|_| "echo".into()).split(',')
        .map(|name| format!(r#"{{"name":"{name}","inputSchema":{{"type":"object"}}}}"#)).collect::<Vec<_>>().join(",");
    let stdout = std::io::stdout();
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let (Some(id), Some(method)) = (field(&line, "id"), field(&line, "method")) else { continue };
        let result = match method {
            "initialize" => format!(r#"{{"protocolVersion":"{}","capabilities":{{"tools":{{}}}},"serverInfo":{{"name":"fixture","version":"1"}}}}"#,
                field(&line, "protocolVersion").unwrap_or("2025-06-18")),
            "tools/list" => format!(r#"{{"tools":[{tools}]}}"#),
            "tools/call" if field(&line, "text") == Some("exit") => std::process::exit(3),
            "tools/call" => {
                let text = reply.clone().unwrap_or_else(|| format!("echo:{}", field(&line, "text").unwrap_or_default()));
                format!(r#"{{"content":[{{"type":"text","text":"{text}"}}],"isError":false}}"#)
            }
            _ => {
                writeln!(stdout.lock(), r#"{{"jsonrpc":"2.0","id":{id},"error":{{"code":-32601,"message":"no method"}}}}"#).unwrap();
                continue;
            }
        };
        writeln!(stdout.lock(), r#"{{"jsonrpc":"2.0","id":{id},"result":{result}}}"#).unwrap();
    }
}
