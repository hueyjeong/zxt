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
    let reply = std::env::var("FIXTURE_REPLY").ok();
    let stdout = std::io::stdout();
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let (Some(id), Some(method)) = (field(&line, "id"), field(&line, "method")) else { continue };
        let result = match method {
            "initialize" => format!(r#"{{"protocolVersion":"{}","capabilities":{{"tools":{{}}}},"serverInfo":{{"name":"fixture","version":"1"}}}}"#,
                field(&line, "protocolVersion").unwrap_or("2025-06-18")),
            "tools/list" => r#"{"tools":[{"name":"echo","description":"echo","inputSchema":{"type":"object","properties":{"text":{"type":"string"}}}}]}"#.into(),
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
