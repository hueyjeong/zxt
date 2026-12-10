//! 명령 원문을 연산자 단위 조각으로 나눈다. 카드의 단계 표시와 자동 실행 판정이 함께 쓴다.
//! 해석이 확실하지 않은 구문은 모두 `Unparsable`이다. 판정 쪽은 이를 확인 대상으로 다룬다.

use serde::Serialize;
use serde_json::{Map, Value};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Shell { Posix, PowerShell }

/// 앞 조각과 이 조각을 잇는 연산자다. `&&`, `||`, `;`·개행, `|`, `&` 순이다.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum Op { And, Or, Then, Pipe, Background }

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Segment {
    /// 첫 조각은 `None`이다.
    pub(super) op: Option<Op>,
    /// 앞뒤 공백을 뺀 원문 조각이다.
    pub(super) text: String,
    /// 따옴표와 이스케이프를 푼 단어다. 비어 있지 않다.
    pub(super) words: Vec<String>,
    /// 따옴표 밖에 `<` 또는 `>`가 있으면 참이다.
    pub(super) redirect: bool,
    /// 따옴표 밖에 글로브 문자(`*`, `?`, `[`)가 있으면 참이다.
    pub(super) glob: bool,
    /// 확장되는 `$`(따옴표 밖이나 큰따옴표 안)가 있으면 참이다.
    pub(super) dollar: bool,
}

#[derive(Debug, Eq, PartialEq)]
pub(super) struct Unparsable;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum Risk { Normal, Danger }

/// 카드의 단계 한 줄이다.
#[derive(Clone, Debug, Serialize)]
pub(super) struct Step { pub(super) op: Option<Op>, pub(super) text: String, pub(super) risk: Risk }

/// 명령 위치에 오면 복합 구문이라 단계로 나눌 수 없는 단어다. fish의 `and`·`or`·`begin`·`end`도 포함한다.
const RESERVED: &[&str] = &["if", "then", "else", "elif", "fi", "for", "while", "until", "do", "done", "case", "esac",
    "function", "select", "{", "}", "!", "[[", "]]", "coproc", "and", "or", "not", "begin", "end", "switch"];
/// PowerShell 예약어다. `select`는 `Select-Object`의 별칭이라 넣지 않는다.
const RESERVED_POWERSHELL: &[&str] = &["function", "filter", "workflow", "configuration", "class", "enum", "trap", "data", "param", "begin",
    "process", "end", "dynamicparam", "if", "elseif", "else", "switch", "while", "for", "do", "until", "try", "catch", "finally", "return",
    "throw", "break", "continue", "exit", "using", "{", "}", "!"];

struct Scan<'a> {
    command: &'a str,
    segments: Vec<Segment>,
    op: Option<Op>,
    start: usize,
    words: Vec<String>,
    word: Option<String>,
    redirect: bool,
    /// 현재 단어에 따옴표 밖 `{`가 있었다. POSIX 중괄호 확장 검사에 쓴다.
    brace: bool,
    ps: bool,
    glob: bool,
    dollar: bool,
}

impl Scan<'_> {
    fn end_word(&mut self) {
        if let Some(word) = self.word.take() { self.words.push(word); }
        self.brace = false;
    }

    fn word(&mut self) -> &mut String { self.word.get_or_insert_with(String::new) }

    /// `end`까지의 조각을 닫는다. `next`가 `None`이면 원문 끝이다.
    fn cut(&mut self, end: usize, next: Option<Op>, newline: bool, resume: usize) -> Result<(), Unparsable> {
        self.end_word();
        let text = self.command[self.start..end].trim();
        self.start = resume;
        if text.is_empty() {
            // 빈 줄, 이항 연산자 뒤 개행, 끝의 `;`·개행만 허용한다.
            return match (next, self.op) {
                (Some(_), _) if newline => Ok(()),
                (None, Some(Op::Then)) if !self.segments.is_empty() => Ok(()),
                _ => Err(Unparsable),
            };
        }
        let words = std::mem::take(&mut self.words);
        let reserved = if self.ps { RESERVED_POWERSHELL } else { RESERVED };
        if words.first().is_none_or(|first| reserved.iter().any(|word| word.eq_ignore_ascii_case(first)))
            || words.iter().any(|word| word == "--%") { return Err(Unparsable); }
        self.segments.push(Segment { op: self.op, text: text.into(), words, redirect: self.redirect, glob: self.glob, dollar: self.dollar });
        self.redirect = false;
        self.glob = false;
        self.dollar = false;
        self.op = next;
        Ok(())
    }
}

/// 따옴표·이스케이프를 인식해 `&&`, `||`, `;`, `|`, `&`, 개행에서 나눈다.
/// 명령 치환, 백틱(POSIX), 프로세스 치환, heredoc, 괄호·중괄호 블록(PowerShell), 주석, 닫히지 않은 따옴표, 제어 문자는 `Unparsable`이다.
pub(super) fn split(command: &str, shell: Shell) -> Result<Vec<Segment>, Unparsable> {
    let ps = shell == Shell::PowerShell;
    // PowerShell은 둥근 따옴표도 따옴표로 읽고 서로 짝을 맞추므로 받지 않는다.
    if command.chars().any(|c| (c.is_control() && c != '\n' && c != '\t') || matches!(c, '\u{2028}' | '\u{2029}')
        || (ps && matches!(c, '\u{2018}'..='\u{201E}'))) { return Err(Unparsable); }
    let escape = if ps { '`' } else { '\\' };
    let chars: Vec<(usize, char)> = command.char_indices().collect();
    let at = |i: usize| chars.get(i).map(|&(_, c)| c);
    let offset = |i: usize| chars.get(i).map_or(command.len(), |&(offset, _)| offset);
    let mut scan = Scan { command, segments: Vec::new(), op: None, start: 0, words: Vec::new(), word: None, redirect: false, brace: false, ps: shell == Shell::PowerShell, glob: false, dollar: false };
    let mut i = 0;
    while let Some(c) = at(i) {
        let next = at(i + 1);
        match c {
            '\'' => {
                scan.word();
                i += 1;
                loop {
                    let c = at(i).ok_or(Unparsable)?;
                    i += 1;
                    // fish는 작은따옴표 안의 `\'`를 이스케이프로 읽는다.
                    if c == '\'' && !ps && at(i.wrapping_sub(2)) == Some('\\') { return Err(Unparsable); }
                    if c == '\'' { break; }
                    scan.word().push(c);
                }
                continue;
            }
            '"' => {
                scan.word();
                i += 1;
                loop {
                    let c = at(i).ok_or(Unparsable)?;
                    let next = at(i + 1);
                    i += 1;
                    match c {
                        '"' => break,
                        '$' if next == Some('(') => return Err(Unparsable),
                        '`' if !ps => return Err(Unparsable),
                        c if c == escape => {
                            let escaped = next.ok_or(Unparsable)?;
                            // POSIX 큰따옴표 안의 `\`는 이 다섯 글자 앞에서만 이스케이프다.
                            if !ps && !matches!(escaped, '$' | '`' | '"' | '\\' | '\n') { scan.word().push(c); continue; }
                            if escaped != '\n' { scan.word().push(escaped); }
                            i += 1;
                        }
                        c => { scan.dollar |= c == '$'; scan.word().push(c) }
                    }
                }
                continue;
            }
            c if c == escape => {
                let escaped = next.ok_or(Unparsable)?;
                if escaped != '\n' { scan.word().push(escaped); }
                i += 2;
                continue;
            }
            '`' | '(' | ')' => return Err(Unparsable),
            '{' | '}' if ps => return Err(Unparsable),
            '@' if ps && matches!(next, Some('(' | '{' | '"' | '\'')) => return Err(Unparsable),
            '#' if scan.word.is_none() => return Err(Unparsable),
            // ANSI-C 따옴표 `$'…'`는 `\'`를 이스케이프로 읽고, `$"…"`는 로캘 번역이다.
            '$' if !ps && matches!(next, Some('\'' | '"')) => return Err(Unparsable),
            '{' if !ps => { scan.brace = true; scan.word().push(c); }
            // 중괄호 확장 `{a,b}`, `{1..3}`은 한 단어를 여러 단어로 바꾼다.
            ',' if !ps && scan.brace => return Err(Unparsable),
            '.' if !ps && scan.brace && next == Some('.') => return Err(Unparsable),
            '<' if ps || next == Some('<') => return Err(Unparsable),
            '<' | '>' => {
                scan.redirect = true;
                scan.word().push(c);
                // `>&`, `>|`, `>>`는 리다이렉션의 일부다.
                if matches!(next, Some('&' | '|' | '>')) { scan.word().push(next.unwrap()); i += 1; }
            }
            '&' if next == Some('>') => { scan.redirect = true; scan.word().push(c); }
            // PowerShell 명령 위치의 `&`는 호출 연산자다.
            '&' if ps && next != Some('&') && scan.word.is_none() && scan.words.is_empty() => scan.word().push(c),
            '&' | '|' | ';' | '\n' => {
                let (op, width) = match (c, next) {
                    ('&', Some('&')) => (Op::And, 2),
                    ('|', Some('|')) => (Op::Or, 2),
                    ('|', Some('&')) | (';', Some(';')) => return Err(Unparsable),
                    ('&', _) => (Op::Background, 1),
                    ('|', _) => (Op::Pipe, 1),
                    _ => (Op::Then, 1),
                };
                if c == ';' && scan.command[scan.start..offset(i)].trim().is_empty() { return Err(Unparsable); }
                scan.cut(offset(i), Some(op), c == '\n', offset(i + width))?;
                i += width;
                continue;
            }
            ' ' | '\t' => scan.end_word(),
            // NBSP 같은 유니코드 공백은 셸마다 구분자 여부가 다르다.
            c if c.is_whitespace() => return Err(Unparsable),
            c => {
                scan.glob |= matches!(c, '*' | '?' | '[');
                scan.dollar |= c == '$';
                scan.word().push(c);
            }
        }
        i += 1;
    }
    scan.cut(command.len(), None, false, command.len())?;
    if scan.segments.is_empty() { return Err(Unparsable); }
    Ok(scan.segments)
}

/// 위험 목록(계획 W9a)에 걸리는 조각이면 참이다. 명령 이름을 정할 수 없으면 위험이다.
/// 명령 이름의 위치다. 앞에 붙은 리다이렉션과 그 대상을 건너뛴다. `2>&1`처럼 대상이 붙은 단어는 하나만 건너뛴다.
fn head(words: &[String]) -> Option<usize> {
    let mut at = 0;
    loop {
        let operator = words.get(at)?.trim_start_matches(|c: char| c.is_ascii_digit());
        if !(operator.starts_with(['<', '>']) || operator.starts_with("&>")) { return Some(at); }
        at += if operator.chars().all(|c| matches!(c, '<' | '>' | '&' | '|')) { 2 } else { 1 };
    }
}

pub(super) fn risky(segment: &Segment, shell: Shell) -> bool {
    if shell == Shell::PowerShell { return risky_powershell(&segment.words); }
    let Some(at) = head(&segment.words) else { return false };
    let name = segment.words[at].as_str();
    let words = segment.words[at + 1..].iter().map(String::as_str);
    // 대입 접두(`LD_PRELOAD=… ls`)와 확장으로 바뀌는 이름은 실제 명령을 알 수 없다.
    if name != "[" && name.contains(['=', '$', '{', '*', '?', '[']) { return true; }
    let name = name.rsplit('/').next().unwrap_or(name);
    let rest: Vec<&str> = words.collect();
    let has = |word: &str| rest.contains(&word);
    let short = |flag: char| rest.iter().any(|word| word.starts_with('-') && !word.starts_with("--") && word.contains(flag));
    match name {
        "rm" | "rmdir" | "dd" | "shred" | "truncate" | "kill" | "pkill" | "shutdown" | "reboot" => true,
        // 래퍼는 뒤의 명령을 실행한다.
        "sudo" | "doas" | "eval" | "env" | "command" | "exec" | "xargs" | "nohup" | "time" | "timeout" | "nice"
            | "noglob" | "repeat" | "nocorrect" => true,
        "sh" | "bash" | "zsh" | "dash" | "ksh" | "fish" => short('c') || has("--command"),
        "find" => rest.iter().any(|word| *word == "-delete" || word.starts_with("-exec") || word.starts_with("-ok")),
        "chmod" | "chown" => has("--recursive") || short('R'),
        "systemctl" => has("stop") || has("restart") || has("disable"),
        "git" => (has("push") && rest.iter().any(|word| *word == "-f" || word.starts_with("--force")))
            || (has("reset") && has("--hard")) || has("clean"),
        "docker" => has("rm") || has("rmi") || (has("system") && has("prune")),
        "kubectl" => has("delete"),
        "terraform" => has("apply") || has("destroy"),
        _ => name.starts_with("mkfs"),
    }
}

/// PowerShell은 대소문자를 가리지 않고, `&`·모듈 한정 이름·`.exe`를 벗겨 비교한다.
fn risky_powershell(words: &[String]) -> bool {
    let bare = |word: &str| {
        let word = word.trim_start_matches('&').to_ascii_lowercase();
        let word = word.rsplit('\\').next().unwrap_or_default().to_owned();
        alias(word.strip_suffix(".exe").map_or(word.clone(), str::to_owned))
    };
    // 명령 위치는 호출 연산자 `&`·`.` 뒤의 단어다.
    let mut position = words.iter().map(String::as_str).skip_while(|word| matches!(*word, "&" | "."));
    let name = position.next().map(bare).unwrap_or_default();
    if name.starts_with('$') || matches!(name.as_str(), "%" | "foreach-object" | "foreach") { return true; }
    words.iter().any(|word| {
        let word = bare(word);
        word.starts_with("format-") || matches!(word.as_str(), "remove-item" | "rm" | "del" | "ri" | "rd" | "rmdir" | "erase"
            | "iex" | "invoke-expression" | "clear-disk" | "stop-computer" | "restart-computer" | "stop-process" | "kill" | "spps"
            | "set-content" | "sc" | "clear-content" | "clc" | "stop-service" | "spsv" | "start-process" | "saps" | "start"
            | "invoke-command" | "icm" | "invoke-item" | "ii")
    })
}

/// 권한 모드다. 설정 값은 `ask`, `readAuto`, `fullAuto`이고 모르는 값은 `ask`다.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum Mode { #[default] Ask, ReadAuto, FullAuto }

/// `run:<토큰 접두>` 규칙이다. 끝의 ` *`는 인자 유무와 무관하게 일치한다.
/// `mcp:<서버>__<도구>` 규칙은 `mcp`에 담고 명령에는 맞추지 않는다. `__` 뒤 끝의 `*`는 그 앞까지의 접두와 일치한다.
#[derive(Clone, Debug, Eq, PartialEq)]
struct Rule { tokens: Vec<String>, rest: bool, target: String, mcp: Option<String> }

impl Rule {
    fn parse(value: &Value) -> Option<Self> {
        let pattern = value.get("pattern")?.as_str()?;
        // `mcp:<서버>__<도구>`이고 `*`는 끝에서 `__` 뒤에만 쓴다. 서버 이름은 `__`를 포함하지 않으므로 접두 일치가 서버를 넘지 않는다.
        if let Some(tool) = pattern.strip_prefix("mcp:") {
            let body = tool.strip_suffix('*').unwrap_or(tool);
            let valid = !body.contains('*') && body.split_once("__").is_some_and(|(server, _)| !server.is_empty());
            return valid.then(|| Self { tokens: Vec::new(), rest: false, target: "*".into(), mcp: Some(tool.to_owned()) });
        }
        let pattern = pattern.strip_prefix("run:")?;
        let target = value.get("target").and_then(Value::as_str).unwrap_or("*").to_owned();
        let (pattern, rest) = pattern.strip_suffix(" *").map_or((pattern, false), |pattern| (pattern, true));
        let tokens: Vec<String> = pattern.split_whitespace().map(str::to_owned).collect();
        (!tokens.is_empty()).then_some(Self { tokens, rest, target, mcp: None })
    }

    /// `tool`은 모델 도구 이름에서 `mcp__`를 뺀 `<서버>__<도구>`다.
    fn matches_mcp(&self, tool: &str) -> bool {
        self.mcp.as_deref().is_some_and(|pattern| match pattern.strip_suffix('*') {
            Some(prefix) => tool.starts_with(prefix),
            None => tool == pattern,
        })
    }

    /// 명령 이름은 위험 판정과 같은 방식으로 정규화해 비교한다(`/bin/rm`, `& Remove-Item`, `kubectl.exe`, `2>x rm`).
    fn matches(&self, words: &[String], target: &str, shell: Shell) -> bool {
        if self.mcp.is_some() { return false; }
        let Some((at, first)) = command(words, shell) else { return false };
        let words = &words[at + 1..];
        let (head, tokens) = self.tokens.split_first().expect("빈 규칙은 parse가 거른다");
        (self.target == "*" || self.target == target) && name(head, shell) == first
            && words.len() >= tokens.len() && (self.rest || words.len() == tokens.len())
            && tokens.iter().zip(words).all(|(token, word)| if shell == Shell::PowerShell { token.eq_ignore_ascii_case(word) } else { token == word })
    }
}

/// `~/.zxt/settings.json`의 `permissions`다. 읽지 못한 항목은 버리고, 없으면 확인 모드다.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) struct Permissions { pub(super) mode: Mode, allow: Vec<Rule>, ask: Vec<Rule>, deny: Vec<Rule>, shells: Vec<(String, Option<Shell>)> }

impl Permissions {
    pub(super) fn load(settings: &Map<String, Value>) -> Self {
        let section = settings.get("permissions");
        let rules = |key: &str| section.and_then(|section| section.get(key)).and_then(Value::as_array)
            .map_or_else(Vec::new, |rules| rules.iter().filter_map(Rule::parse).collect());
        let mode = match section.and_then(|section| section.get("mode")).and_then(Value::as_str) {
            Some("readAuto") => Mode::ReadAuto,
            Some("fullAuto") => Mode::FullAuto,
            _ => Mode::Ask,
        };
        // 원격 대상의 셸은 `profiles.<대상 ID>.shell`에 `posix`·`powershell`로 명시한 경우만 안다. 없거나 `none`이면 모른다.
        // `none`은 메인 터미널에 종료 표지 없이 입력하도록 따로 남긴다.
        let shells = settings.get("profiles").and_then(Value::as_object).map_or_else(Vec::new, |profiles| profiles.iter()
            .filter_map(|(id, profile)| match profile.get("shell").and_then(Value::as_str) {
                Some("posix") => Some((id.clone(), Some(Shell::Posix))),
                Some("powershell") => Some((id.clone(), Some(Shell::PowerShell))),
                Some("none") => Some((id.clone(), None)),
                _ => None,
            }).collect());
        Self { mode, allow: rules("allow"), ask: rules("ask"), deny: rules("deny"), shells }
    }

    /// 설정 파일을 읽기만 한다. 손상 파일을 옮기는 `settings::load`와 달리 파일을 고치지 않고, 읽거나 파싱하지 못하면 확인 모드다.
    pub(super) fn read(path: &std::path::Path) -> Self {
        match std::fs::read_to_string(path) {
            Ok(text) => serde_json::from_str::<Map<String, Value>>(text.trim_start_matches('\u{feff}')).map_or_else(|_| Self::default(), |settings| Self::load(&settings)),
            Err(_) => Self::default(),
        }
    }

    /// 원격 대상에 설정된 셸이다.
    pub(super) fn shell(&self, target: &str) -> Option<Shell> {
        self.shells.iter().find(|(id, _)| id == target).and_then(|(_, shell)| *shell)
    }

    /// `profiles.<대상 ID>.shell`이 `none`이다.
    pub(super) fn shell_none(&self, target: &str) -> bool {
        self.shells.iter().any(|(id, shell)| id == target && shell.is_none())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Verdict { Allow, Ask, Deny }

/// 뒤의 명령이나 코드를 실행하는 명령이다. 자동 실행과 **항상 허용**에서 뺀다.
/// 모든 모드에서 묻는다. 위험 목록은 첫 명령 이름만 보므로 래퍼 뒤의 명령이나 코드 인자는 판정할 수 없다.
const LAUNCHERS: &[&str] = &["sudo", "doas", "su", "runuser", "env", "command", "builtin", "exec", "xargs", "nohup", "time", "timeout",
    "nice", "ionice", "noglob", "repeat", "nocorrect", "eval", "source", ".", "ssh", "watch", "strace", "chroot", "unshare", "nsenter",
    "setsid", "stdbuf", "unbuffer", "flock", "parallel", "busybox", "script", "taskset", "chrt", "pkexec", "systemd-run", "firejail", "bwrap",
    "fakeroot", "proxychains", "proxychains4", "torsocks", "ltrace", "gdb", "valgrind", "tmux", "screen", "at", "vi", "vim", "nvim", "trap", "alias", "set-alias", "new-alias", "forfiles", "conhost",
    "sh", "bash", "zsh", "dash", "ksh", "fish", "python", "python2", "python3", "node", "deno", "bun", "perl", "ruby", "php", "lua",
    "tclsh", "expect", "awk", "gawk", "mawk", "nawk", "sed", "osascript",
    "pwsh", "powershell", "cmd", "wsl", "wscript", "cscript", "mshta", "rundll32", "&", "iex", "invoke-expression", "invoke-command", "start-process"];

/// 하위 명령으로 동작이 갈리는 명령이다. **항상 허용** 제안은 하위 명령까지 있어야 낸다.
const SUBCOMMANDS: &[&str] = &["git", "kubectl", "docker", "podman", "systemctl", "aws", "gcloud", "az", "npm", "pnpm", "yarn", "cargo",
    "helm", "terraform", "brew", "apt", "apt-get", "dnf", "yum", "pip", "pip3", "go", "dotnet", "gh", "journalctl", "service"];

/// 비밀 경로 구간의 예다. 글로브 인자가 이 중 하나와 일치할 수 있으면 비밀 읽기로 본다.
const SECRET_SAMPLES: &[&str] = &[".aws", ".ssh", ".gnupg", ".netrc", "credentials", ".env", ".env.local", "id_rsa", "id_ed25519", "id_ecdsa",
    "a.pem", "a.key", ".kube", ".git-credentials", ".docker", ".npmrc", ".pypirc", ".vault-token", ".bash_history", ".zsh_history", ".history",
    "consolehost_history.txt", "environ", "cmdline",
    "access_tokens.db", "msal_token_cache.json", "a.tfstate", "a.tfvars", ".pgpass", ".my.cnf",
    ".s3cfg", ".boto", ".azure", "gcloud", ".password-store", "rclone.conf", "winscp.ini", "sitemanager.xml", "gradle.properties", ".htpasswd",
    "a.ppk", "a.p12", "a.pfx", "a.jks", "a.keystore", "a.kdbx"];

/// 점 디렉터리 아래에서만 글로브와 맞추는 자격 파일 표본이다(`~/.config/gcloud/ap*`).
const DOTTED_SAMPLES: &[&str] = &["credentials.json", "credentials.toml", "credentials.db", "credentials.tfrc.json", "application_default_credentials.json"];

/// 소스 파일 확장자다. 넓은 비밀 말(`token` 등)은 이 확장자로 끝나는 이름에 적용하지 않는다.
const SOURCE: &[&str] = &[".py", ".rs", ".ts", ".tsx", ".js", ".go", ".java", ".rb", ".md", ".css", ".html"];

/// 이름을 `.`·`_`·`-`·공백으로 나눈 토큰으로 자격 증명 파일을 본다(`client_secret.json`은 비밀, `tokenizer.py`는 아님).
/// 넓은 말(`token`, `password` 등)은 마지막 구간에만, 소스 확장자가 아닐 때만 적용한다.
fn secret_name(part: &str, last: bool) -> bool {
    let tokens = || part.split(['.', '_', '-', ' ']);
    let broad = last && !SOURCE.iter().any(|extension| part.ends_with(extension));
    tokens().any(|token| matches!(token, "credential" | "credentials" | "gshadow" | "sudoers" | "tfstate" | "tfvars" | "htpasswd"))
        || (broad && tokens().any(|token| matches!(token, "token" | "tokens" | "secret" | "secrets" | "passwd" | "shadow" | "keyring" | "keychain")
            || token.starts_with("passw") || token.ends_with("password") || token.ends_with("token") || token.ends_with("tokens")))
        || part.starts_with("ssh_host_")
        || [".ppk", ".p12", ".pfx", ".jks", ".keystore", ".kdbx"].iter().any(|extension| part.ends_with(extension))
        || matches!(part, ".pgpass" | ".my.cnf" | ".s3cfg" | ".boto" | ".azure" | "gcloud" | "rclone.conf" | "winscp.ini" | "sitemanager.xml"
            | "gradle.properties")
}

/// 읽기 자동 표: 명령, 허용 하위 명령(비면 제한 없음), 허용 옵션이다. 표에 없는 옵션은 묻는다.
/// 쓰지 않고, 다른 코드를 실행하지 않고, 네트워크 대상을 바꾸지 않는 옵션만 둔다. 끝의 `:`은 값을 받는 짧은 옵션이다(`-n5`).
const READ: &[(&str, &[&str], &[&str])] = &[
    ("ls", &[], &["-l", "-a", "-A", "-h", "-t", "-r", "-S", "-1", "-d", "-R", "-F", "-i"]), ("pwd", &[], &[]), ("whoami", &[], &[]),
    ("id", &[], &["-u", "-g", "-G", "-n"]), ("uname", &[], &["-a", "-r", "-s", "-m", "-n", "-o"]), ("uptime", &[], &["-p", "-s"]),
    ("df", &[], &["-h", "-T", "-i", "-k"]), ("du", &[], &["-h", "-s", "-d:", "-c", "-a", "-k"]), ("free", &[], &["-h", "-m", "-g", "-k", "-t"]),
    ("ps", &[], &["-e", "-f", "-o:", "-p:", "-u:", "-A", "-l"]), ("cat", &[], &["-n", "-A", "-v"]), ("head", &[], &["-n:", "-c:"]),
    ("tail", &[], &["-n:", "-c:"]), ("wc", &[], &["-l", "-w", "-c", "-m"]),
    ("grep", &[], &["-i", "-n", "-v", "-E", "-F", "-c", "-l", "-w", "-x", "-o", "-H", "-h", "-A:", "-B:", "-C:", "-m:", "-e:"]),
    ("stat", &[], &["-L"]), ("which", &[], &["-a"]), ("echo", &[], &["-n", "-e"]), ("nproc", &[], &[]), ("lsblk", &[], &["-f", "-l", "-a"]),
    ("lscpu", &[], &[]), ("date", &[], &["-u"]), ("sort", &[], &["-n", "-r", "-u", "-k:", "-t:", "-h", "-f"]), ("cut", &[], &["-d:", "-f:", "-c:"]),
    ("systemctl", &["status", "is-active", "is-enabled", "list-units", "list-unit-files"], &["--no-pager", "-l", "-a", "--all"]),
    ("docker", &["ps", "images", "logs", "version", "info"], &["-a", "-q", "--no-trunc", "--tail", "-n:", "--since", "-t"]),
    ("journalctl", &[], &["-u:", "-n:", "-b", "-k", "-r", "-p:", "--since", "--until", "--no-pager"]),
];

/// 표의 허용 옵션만 쓰였는지 본다. 긴 옵션은 `=` 앞 이름의 정확한 일치, 짧은 옵션 묶음은 글자마다 본다. `--` 뒤는 인자다.
fn allowed_options(words: &[String], allowed: &[&str]) -> bool {
    for word in words {
        if word == "--" { return true; }
        if let Some(long) = word.strip_prefix("--") {
            let name = format!("--{}", long.split('=').next().unwrap_or_default());
            if !allowed.iter().any(|option| option.trim_end_matches(':') == name) { return false; }
        } else if let Some(short) = word.strip_prefix('-').filter(|short| !short.is_empty()) {
            for c in short.chars() {
                let flag = format!("-{c}");
                if allowed.contains(&format!("{flag}:").as_str()) { break; }
                if !allowed.contains(&flag.as_str()) { return false; }
            }
        }
    }
    true
}

/// PowerShell 읽기 자동 표다. cmdlet별 허용 매개변수(정식 이름, 대소문자 무시, 정확히 일치)만 두고 약어와 나머지는 묻는다.
/// 별칭은 `ALIASES`로 정식 이름으로 바꾼 뒤 본다.
const READ_POWERSHELL: &[(&str, &[&str])] = &[
    ("get-childitem", &["-path", "-literalpath", "-filter", "-name", "-force", "-directory", "-file", "-hidden", "-include", "-exclude", "-recurse", "-depth"]),
    ("get-content", &["-path", "-literalpath", "-tail", "-totalcount", "-head", "-raw", "-encoding"]),
    ("get-process", &["-name", "-id"]), ("get-service", &["-name", "-displayname", "-include", "-exclude", "-dependentservices", "-requiredservices"]),
    ("get-location", &[]), ("get-date", &["-format", "-uformat", "-date"]), ("test-path", &["-path", "-literalpath", "-pathtype", "-isvalid"]),
    ("get-item", &["-path", "-literalpath", "-force"]), ("get-command", &["-name", "-module", "-commandtype"]),
    ("get-help", &["-name", "-full", "-examples", "-detailed", "-parameter"]), ("get-host", &[]), ("get-module", &["-name", "-listavailable", "-all"]),
    ("get-psdrive", &["-name", "-psprovider"]), ("get-volume", &["-driveletter"]), ("get-disk", &["-number"]), ("get-partition", &["-disknumber", "-driveletter"]),
    ("get-netipaddress", &["-addressfamily", "-interfacealias", "-interfaceindex"]), ("get-netadapter", &["-name", "-physical"]),
    ("get-nettcpconnection", &["-state", "-localport", "-remoteport", "-owningprocess"]), ("get-computerinfo", &["-property"]),
    ("get-hotfix", &["-id", "-description"]), ("get-winevent", &["-logname", "-maxevents", "-oldest", "-listlog"]),
    ("get-filehash", &["-path", "-literalpath", "-algorithm"]), ("get-acl", &["-path", "-literalpath"]), ("get-culture", &[]),
    ("get-timezone", &["-id", "-name", "-listavailable"]), ("get-uptime", &["-since"]), ("get-alias", &["-name", "-definition"]),
    ("get-member", &["-name", "-membertype"]),
    ("select-object", &["-property", "-first", "-last", "-skip", "-unique", "-expandproperty", "-excludeproperty", "-index"]),
    ("where-object", &["-property", "-value", "-eq", "-ne", "-gt", "-ge", "-lt", "-le", "-like", "-notlike", "-match", "-notmatch", "-contains",
        "-notcontains", "-in", "-notin", "-ceq", "-cne", "-clike", "-cmatch", "-is", "-isnot"]),
    ("measure-object", &["-property", "-sum", "-average", "-maximum", "-minimum", "-line", "-word", "-character"]),
    ("sort-object", &["-property", "-descending", "-unique", "-top", "-bottom"]), ("group-object", &["-property", "-noelement"]),
    ("select-string", &["-path", "-literalpath", "-pattern", "-simplematch", "-casesensitive", "-notmatch", "-context", "-allmatches", "-list", "-encoding"]),
    ("out-string", &["-width", "-stream"]), ("convertto-json", &["-depth", "-compress"]), ("convertto-csv", &["-notypeinformation", "-delimiter"]),
    ("resolve-path", &["-path", "-literalpath", "-relative"]), ("split-path", &["-path", "-parent", "-leaf", "-extension", "-leafbase", "-qualifier"]),
    ("join-path", &["-path", "-childpath"]), ("write-output", &["-noenumerate"]),
];

/// PowerShell 기본 별칭과 정식 이름이다. 판정(읽기 표, 위험, 래퍼, 규칙)은 정식 이름으로 한다.
const ALIASES: &[(&str, &str)] = &[
    ("gci", "get-childitem"), ("ls", "get-childitem"), ("dir", "get-childitem"), ("cat", "get-content"), ("gc", "get-content"),
    ("type", "get-content"), ("gps", "get-process"), ("ps", "get-process"), ("gsv", "get-service"), ("gl", "get-location"),
    ("pwd", "get-location"), ("gi", "get-item"), ("gcm", "get-command"), ("gm", "get-member"), ("gal", "get-alias"), ("gdr", "get-psdrive"),
    ("gmo", "get-module"), ("select", "select-object"), ("where", "where-object"), ("?", "where-object"), ("measure", "measure-object"),
    ("sort", "sort-object"), ("group", "group-object"), ("sls", "select-string"), ("echo", "write-output"), ("write", "write-output"),
    ("rvpa", "resolve-path"), ("ri", "remove-item"), ("rm", "remove-item"), ("del", "remove-item"), ("erase", "remove-item"),
    ("rd", "remove-item"), ("rmdir", "remove-item"), ("iex", "invoke-expression"), ("icm", "invoke-command"), ("ii", "invoke-item"),
    ("kill", "stop-process"), ("spps", "stop-process"), ("spsv", "stop-service"), ("sc", "set-content"), ("clc", "clear-content"),
    ("start", "start-process"), ("saps", "start-process"), ("%", "foreach-object"), ("foreach", "foreach-object"), ("gv", "get-variable"),
    ("ghy", "get-history"), ("h", "get-history"), ("history", "get-history"), ("gp", "get-itemproperty"), ("cb", "get-clipboard"),
    ("iwr", "invoke-webrequest"), ("curl", "invoke-webrequest"), ("wget", "invoke-webrequest"), ("irm", "invoke-restmethod"),
    ("cpi", "copy-item"), ("copy", "copy-item"), ("cp", "copy-item"), ("mi", "move-item"), ("move", "move-item"), ("mv", "move-item"),
    ("ni", "new-item"), ("ac", "add-content"), ("sl", "set-location"), ("cd", "set-location"), ("chdir", "set-location"),
];

fn alias(name: String) -> String {
    ALIASES.iter().find(|(alias, _)| *alias == name).map_or(name, |(_, canonical)| (*canonical).to_owned())
}

fn name(word: &str, shell: Shell) -> String {
    let name = word.rsplit(if shell == Shell::PowerShell { &['/', '\\'][..] } else { &['/'][..] }).next().unwrap_or_default();
    if shell == Shell::PowerShell { let name = name.to_ascii_lowercase(); alias(name.strip_suffix(".exe").map_or(name.clone(), str::to_owned)) } else { name.to_owned() }
}

/// 명령 위치와 정규화한 이름이다. 앞 리다이렉션과 PowerShell 호출 연산자(`&`, `.`)를 건너뛴다.
fn command(words: &[String], shell: Shell) -> Option<(usize, String)> {
    let mut at = head(words)?;
    if shell == Shell::PowerShell {
        while matches!(words.get(at)?.as_str(), "&" | ".") { at += 1; }
        return Some((at, name(words[at].trim_start_matches('&'), shell)));
    }
    Some((at, name(&words[at], shell)))
}

/// 위험 판정이다. 원격 대상은 적힌 셸이 틀릴 수 있어 POSIX와 PowerShell 목록을 모두 본다.
pub(super) fn dangerous(segment: &Segment, shell: Shell, remote: bool) -> bool {
    risky(segment, shell) || (remote && risky(segment, if shell == Shell::Posix { Shell::PowerShell } else { Shell::Posix }))
}

/// 원격 대상은 적힌 셸이 틀릴 수 있어 PowerShell 정규화(`CMD.exe`, `powershell.exe`)로도 본다.
fn launcher(segment: &Segment, shell: Shell, remote: bool) -> bool {
    let Some(at) = head(&segment.words) else { return false };
    let hit = |name: String| LAUNCHERS.contains(&name.as_str()) || name.starts_with("python") || name.starts_with('&');
    // PowerShell `&cmd`는 호출 연산자다.
    let rest = &segment.words[at + 1..];
    // 인자로 다른 명령을 실행하게 하는 형태다.
    let runs = match name(&segment.words[at], Shell::Posix).as_str() {
        "git" => rest.iter().any(|word| word.trim_start_matches("-c").starts_with("alias.")),
        "tar" => rest.iter().any(|word| ["--checkpoint-action", "--to-command", "--use-compress-program", "--info-script", "--new-volume-script", "-I", "-F"]
            .iter().any(|option| word.starts_with(option))),
        "rsync" => rest.iter().any(|word| word.starts_with("-e") || word.starts_with("--rsh") || (word.starts_with('-') && !word.starts_with("--") && word.contains('e'))),
        _ => false,
    };
    runs || hit(name(&segment.words[at], shell)) || (remote && hit(name(&segment.words[at], Shell::PowerShell)))
}

/// 셸 글로브 `*`·`?`·`[…]`가 `name`과 일치할 수 있으면 참이다.
fn glob(pattern: &[char], name: &[char]) -> bool {
    match pattern.split_first() {
        None => name.is_empty(),
        Some(('*', rest)) => (0..=name.len()).any(|i| glob(rest, &name[i..])),
        Some(('?', rest)) => !name.is_empty() && glob(rest, &name[1..]),
        Some(('[', rest)) if rest.iter().skip(1).any(|&c| c == ']') => {
            let end = 1 + rest.iter().skip(1).position(|&c| c == ']').unwrap_or_default();
            let Some((&c, tail)) = name.split_first() else { return false };
            let (negate, class) = match rest[..end].split_first() { Some(('!' | '^', class)) => (true, class), _ => (false, &rest[..end]) };
            let hit = class.contains(&c) || class.windows(3).any(|w| w[1] == '-' && w[0] <= c && c <= w[2]);
            hit != negate && glob(&rest[end + 1..], tail)
        }
        Some((c, rest)) => name.first() == Some(c) && glob(rest, &name[1..]),
    }
}

/// `globbed`는 조각에 따옴표 밖 글로브가 있음, `dotted`는 앞 구간에 점 디렉터리가 있음, `last`는 마지막 구간임이다.
fn secret_part(part: &str, shell: Shell, globbed: bool, dotted: bool, last: bool) -> bool {
    if globbed && part.contains(['*', '?', '[']) {
        let pattern: Vec<char> = part.chars().collect();
        // POSIX 글로브는 점으로 시작하는 이름을 점을 직접 쓴 패턴만 찾는다.
        return SECRET_SAMPLES.iter().chain(DOTTED_SAMPLES.iter().filter(|_| dotted))
            .any(|sample| (shell == Shell::PowerShell || !sample.starts_with('.') || part.starts_with('.'))
                && glob(&pattern, &sample.chars().collect::<Vec<_>>()));
    }
    SECRET_SAMPLES.contains(&part) || part.starts_with(".env") || part.starts_with("id_") || part.ends_with(".pem") || part.ends_with(".key")
        || part.ends_with("_history") || secret_name(part, last)
}

/// 홈, 루트, 설정 디렉터리처럼 비밀 경로를 품은 상위 디렉터리다.
fn home_like(word: &str) -> bool {
    let word = word.trim_end_matches('/');
    let parts: Vec<&str> = word.split('/').collect();
    matches!(word, "" | "~" | "$home" | "${home}" | "$env:userprofile" | "%userprofile%" | "/home" | "/root" | "/users" | "c:" | "c:/users")
        || (parts.len() == 3 && matches!(parts[..2], ["", "home"] | ["", "users"] | ["c:", "users"]))
        || matches!(parts.last(), Some(&(".config" | ".local")))
}

/// 출력이 모델과 대화로 가므로 환경 변수와 비밀 경로를 읽는 형태는 모든 모드에서 묻는다.
fn secret(segment: &Segment, shell: Shell) -> bool {
    let Some(at) = head(&segment.words) else { return false };
    let command = name(&segment.words[at], shell);
    let args: Vec<String> = segment.words[at + 1..].iter().map(|word| word.to_ascii_lowercase().replace('\\', "/")).collect();
    let short = |flags: &[char]| args.iter().any(|word| word.starts_with('-') && !word.starts_with("--") && word.contains(flags));
    let recursive = match command.as_str() {
        "grep" | "egrep" | "fgrep" => short(&['r']) || args.iter().any(|word| word.starts_with("--recursive") || word.starts_with("--dereference-recursive")),
        "rg" | "ag" | "ack" | "find" | "tree" => true,
        "get-childitem" if shell == Shell::PowerShell => args.iter().any(|word| word.starts_with("-r") || word.starts_with("-dep")),
        _ => false,
    };
    matches!(command.as_str(), "env" | "printenv" | "set" | "export" | "declare" | "compgen" | "get-clipboard" | "get-secret" | "get-credential"
        | "get-variable" | "get-history")
        || (shell == Shell::PowerShell && args.iter().any(|word| word.contains("variable:")))
        // PowerShell 스크립트 블록 로그는 실행한 명령(비밀이 든 명령줄 포함)을 담는다.
        || (command == "get-winevent" && args.iter().any(|word| word.contains("powershell")))
        // BSD 형식 `ps e`는 환경 변수를 찍는다.
        || (command == "ps" && segment.words[at + 1..].iter().any(|word| (word.contains('e') && word.chars().all(|c| "aAcCeEfghjlLmMnNOpPrsSTuUvwWxXZ".contains(c)))
            || (word.starts_with('-') && word.contains('E'))))
        || (command == "kubectl" && args.iter().any(|word| word.contains("secret")))
        || (recursive && args.iter().any(|word| home_like(word)))
        // 앞에 붙은 리다이렉션 대상(`<~/.aws/credentials cat`)까지 모든 단어를 보고, `-Path:.env`는 값도 떼어 본다.
        || segment.words.iter().map(|word| word.to_ascii_lowercase().replace('\\', "/")).flat_map(|word| {
            let value = word.strip_prefix('-').and_then(|rest| rest.split_once(':')).map(|(_, value)| value.to_string());
            std::iter::once(word).chain(value)
        }).any(|word| {
            word.contains("env:") || word.contains(".kube/config") || word.contains(".config/gh") || word.contains(".m2/settings.xml")
                // 공백이 든 인자는 경로 구분자가 있을 때만 경로로 본다(커밋 메시지 등). `/etc/passwd`는 해시가 없는 공개 파일이다.
                || (!(word.contains(char::is_whitespace) && !word.contains('/')) && word != "/etc/passwd" && {
                let parts: Vec<&str> = word.trim_end_matches('/').split('/').collect();
                parts.iter().enumerate().any(|(at, part)| secret_part(part, shell, segment.glob,
                    parts[..at].iter().any(|parent| parent.starts_with('.') && !matches!(*parent, "." | "..")), at + 1 == parts.len()))
            })
        })
}

/// 파일 내용을 읽는 명령이다. 경로 인자에 글로브가 있으면 읽는 대상을 글자 그대로 알 수 없어 묻는다.
const CONTENT_READERS: &[&str] = &["cat", "head", "tail", "grep", "wc", "sort", "cut", "get-content", "select-string", "get-filehash"];

/// 파이프 둘째 조각 이후에서 받은 이름의 파일·항목을 여는 PowerShell 명령이다.
const PIPE_OPENERS: &[&str] = &["get-content", "select-string", "get-filehash", "get-item", "get-acl", "get-childitem"];

/// 읽기 자동 표다. `remote` PowerShell 대상은 실제 별칭이 다를 수 있어 정식 이름만 맞춘다.
/// PowerShell 읽기 표 cmdlet의 인자 값은 ASCII 글자·숫자와 `_ . / \ -` 공백만 받는다. 앞머리는 `X:\`·`X:/`·`~\`·`~/`만 허용하고,
/// 공백이나 점으로 끝나면 묻는다(`C:.env`, `a,.env`, `'.env '`, en dash 매개변수).
fn plain_value(value: &str) -> bool {
    let bytes = value.as_bytes();
    let rest = if bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && matches!(bytes[2], b'\\' | b'/') { &value[3..] }
        else if value.starts_with("~\\") || value.starts_with("~/") { &value[2..] } else { value };
    // 끝 점은 Windows가 지운다(`.env.`→`.env`). 현재·상위 폴더(`.`, `..`)만 받는다.
    let dots = matches!(value.rsplit(['\\', '/']).next(), Some("." | ".."));
    !value.is_empty() && !value.ends_with(' ') && (dots || !value.ends_with('.'))
        && rest.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '/' | '\\' | '-' | ' '))
}

fn read_only(segment: &Segment, shell: Shell, remote: bool) -> bool {
    let words = &segment.words;
    let Some((at, name)) = command(words, shell) else { return false };
    if CONTENT_READERS.contains(&name.as_str()) && segment.glob { return false; }
    // 장치 파일은 내용이 끝나지 않거나 하드웨어를 읽는다.
    if CONTENT_READERS.contains(&name.as_str()) && words[at + 1..].iter().any(|word| word.starts_with("/dev/") && word != "/dev/null") { return false; }
    if shell == Shell::PowerShell {
        if at != 0 || (remote && words[0].to_ascii_lowercase().trim_end_matches(".exe") != name) { return false; }
        let Some((_, parameters)) = READ_POWERSHELL.iter().find(|(cmdlet, _)| *cmdlet == name) else { return false };
        // Select-String의 패턴 자리(`-Pattern` 값, 첫 위치 인자)는 값 검사에서 뺀다.
        let pattern = if name != "select-string" { None } else {
            words.iter().position(|word| word.eq_ignore_ascii_case("-pattern")).map(|at| at + 1)
                .or(words.get(1).filter(|word| !word.starts_with('-')).map(|_| 1))
        };
        return words.iter().enumerate().skip(1).all(|(at, word)| {
            let lower = word.to_ascii_lowercase();
            // UNC·공급자 경로는 원격 호스트에 Windows 인증을 보낸다.
            if lower.contains("\\\\") || lower.contains("//") || lower.contains("::") { return false; }
            if Some(at) == pattern { return true; }
            match lower.strip_prefix('-') {
                Some(_) => {
                    let (flag, value) = lower.split_once(':').map_or((lower.as_str(), None), |(flag, value)| (flag, Some(value)));
                    parameters.contains(&flag) && (flag == "-pattern" || value.is_none_or(plain_value))
                }
                None => plain_value(word),
            }
        });
    }
    let Some((_, subcommands, allowed)) = READ.iter().find(|(name, ..)| *name == words[0]) else { return false };
    let rest = if subcommands.is_empty() { 1 } else { 2 };
    // `date 0101000030`은 시각을 바꾼다. 인자는 `+형식`만 받는다.
    if name == "date" && words[1..].iter().any(|word| !word.starts_with('-') && !word.starts_with('+')) { return false; }
    // BSD ps의 `-e`는 환경 변수를 보인다. 로컬 Linux에서만 받는다.
    if name == "ps" && words[1..].iter().any(|word| word.starts_with('-') && !word.starts_with("--") && word.contains('e'))
        && !(cfg!(target_os = "linux") && !remote) { return false; }
    (subcommands.is_empty() || words.get(1).is_some_and(|sub| subcommands.contains(&sub.as_str()))) && {
        // `head -5`·`tail -20`의 숫자 옵션은 줄 수다.
        let lines = matches!(name.as_str(), "head" | "tail");
        let options: Vec<String> = words[rest.min(words.len())..].iter()
            .filter(|word| !(lines && word.len() > 1 && word.starts_with('-') && word[1..].chars().all(|c| c.is_ascii_digit()))).cloned().collect();
        allowed_options(&options, allowed)
    }
}

/// 판정 순서: `deny` 규칙 > `ask` 규칙 > 분해 불가·셸 미확인·위험·비밀 읽기·래퍼·인터프리터 > 전체 자동 > 단일 명령의 읽기 표·`allow` 규칙.
/// 읽기 표는 리다이렉션·변수 확장이 없는 단일 명령과 파이프로만 이은 명령에, `allow` 규칙은 단일 명령에만 적용한다.
/// `remote`는 로컬이 아닌 대상이다. 적힌 셸이 실제와 다를 수 있어 위험은 두 목록을 모두 보고, POSIX 읽기 자동은 cmd.exe 특수 문자를 묻는다.
pub(super) fn classify(command: &str, segments: Option<&[Segment]>, permissions: &Permissions, target: &str, shell: Shell, shell_known: bool,
    remote: bool) -> Verdict {
    let hit = |rules: &[Rule]| match segments {
        Some(segments) => segments.iter().any(|segment| rules.iter().any(|rule| rule.matches(&segment.words, target, shell))),
        // 분해 불가는 공백으로 나눈 단어로 거부 규칙만 본다.
        None => {
            let words: Vec<String> = command.split_whitespace().map(|word| word.trim_matches(['"', '\'']).trim_start_matches('\\').to_owned()).collect();
            rules.iter().any(|rule| rule.matches(&words, target, shell))
        }
    };
    if hit(&permissions.deny) { return Verdict::Deny; }
    let Some(segments) = segments else { return Verdict::Ask };
    if hit(&permissions.ask) || !shell_known || segments.iter().any(|segment| dangerous(segment, shell, remote) || secret(segment, shell) || launcher(segment, shell, remote)) {
        return Verdict::Ask;
    }
    if permissions.mode == Mode::FullAuto { return Verdict::Allow; }
    // 원격 셸이 실제로 cmd.exe면 따옴표 안의 `&`·`|`도 명령을 잇는다.
    let special: &[char] = if remote && shell == Shell::Posix { &['$', '&', '|', '%', '^', '<', '>'] } else { &[] };
    // 확장되는 `$`만 본다(`grep 'error$' f`는 그대로 읽는다).
    if segments.iter().any(|segment| segment.redirect || segment.dollar || segment.words.iter().any(|word| word.contains(special))) { return Verdict::Ask; }
    // 허용 규칙과 읽기 표는 경로로 부른 실행 파일(`./cat`, `.\Get-ChildItem.exe`)에 맞추지 않는다. 거부·확인 규칙은 정규화해 넓게 잡는다.
    let pathless = |segment: &Segment| self::command(&segment.words, shell).is_some_and(|(at, _)| !segment.words[at].contains(['/', '\\']));
    if !segments.iter().all(pathless) { return Verdict::Ask; }
    if let [single] = segments && permissions.allow.iter().any(|rule| rule.matches(&single.words, target, shell)) { return Verdict::Allow; }
    // 파이프로만 이은 명령은 모든 조각이 읽기 표에 있을 때만 바로 실행한다. 원격은 실제 셸이 다를 수 있어 묻는다.
    let piped = segments[1..].iter().all(|segment| segment.op == Some(Op::Pipe)) && (segments.len() == 1 || !remote);
    // 둘째 조각 이후의 PowerShell 명령은 받은 이름의 파일을 열 수 있다.
    // 둘째 조각 이후의 PowerShell 명령은 받은 이름의 파일을 열 수 있다. 바로 앞이 get-content인 select-string만 받은 줄을 거른다.
    let name = |segment: &Segment| self::command(&segment.words, shell).map(|(_, name)| name).unwrap_or_default();
    let opens = shell == Shell::PowerShell && segments.iter().enumerate().skip(1).any(|(at, segment)| PIPE_OPENERS.contains(&name(segment).as_str())
        && !(name(segment) == "select-string" && name(&segments[at - 1]) == "get-content"));
    if permissions.mode == Mode::ReadAuto && piped && !opens && segments.iter().all(|segment| read_only(segment, shell, remote)) { Verdict::Allow } else { Verdict::Ask }
}

/// MCP 도구 호출의 판정이다. 모드와 무관하게 `deny` > `ask` > `allow` 규칙 순이고, 규칙이 없으면 묻는다.
pub(super) fn classify_mcp(tool: &str, permissions: &Permissions) -> Verdict {
    let tool = tool.strip_prefix("mcp__").unwrap_or(tool);
    let hit = |rules: &[Rule]| rules.iter().any(|rule| rule.matches_mcp(tool));
    if hit(&permissions.deny) { Verdict::Deny } else if hit(&permissions.ask) { Verdict::Ask }
    else if hit(&permissions.allow) { Verdict::Allow } else { Verdict::Ask }
}

/// **항상 허용** 제안 패턴이다. "명령 + 첫 하위 명령"까지이고, 규칙이 자동 실행으로 이어질 수 있는 단일 명령에만 낸다.
/// 명령 바로 뒤가 옵션이거나 하위 명령이 필요한 명령에 하위 명령이 없으면 패턴이 명령 전체로 넓어지므로 내지 않는다.
pub(super) fn suggestion(segments: Option<&[Segment]>, shell: Shell, shell_known: bool, remote: bool) -> Option<String> {
    let [single] = segments? else { return None };
    if !shell_known || single.redirect || launcher(single, shell, remote) || dangerous(single, shell, remote) || secret(single, shell)
        || single.words.iter().any(|word| word.contains('$')) { return None; }
    let token = |word: &String| !word.is_empty() && word.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':'));
    let first = single.words.first().filter(|word| token(word))?;
    match single.words.get(1) {
        Some(sub) if token(sub) && !sub.starts_with('-') => Some(format!("run:{first} {sub} *")),
        None if !SUBCOMMANDS.contains(&first.to_ascii_lowercase().as_str()) => Some(format!("run:{first} *")),
        _ => None,
    }
}

/// 메인 터미널에 넣을 수 있는 한 줄 명령이다. 분해 불가, 제어 문자(개행·탭 포함), 끝의 `&`, 따옴표 밖 `#` 주석, 닫히지 않은 따옴표,
/// heredoc·here-string, 명령 치환이 있으면 거짓이다. 셸이 다음 줄을 기다리면 다음 입력이 그 안으로 들어가기 때문이다.
/// POSIX는 짝 없는 끝의 `\`와 `;`, 작은따옴표 밖 `!`, 줄 맨 앞 `^`도 거짓이다. bash·zsh가 히스토리 확장으로 이전 명령을 다시 실행한다.
pub(super) fn one_line(command: &str, shell: Shell) -> bool {
    let posix = shell == Shell::Posix;
    let trimmed = command.trim_end();
    // 끝 문자 바로 앞의 `\` 개수가 홀수면 그 문자는 이스케이프된 것이다(`find … \;`, `echo a \\`).
    let escaped = |end: usize| trimmed[..end].chars().rev().take_while(|&c| c == '\\').count() % 2 == 1;
    let unescaped_end = |c: char| trimmed.ends_with(c) && !escaped(trimmed.len() - c.len_utf8());
    if trimmed.trim().is_empty() || split(command, shell).is_err() || trimmed.ends_with('&')
        || command.chars().any(|c| matches!(c, '\u{0}'..='\u{1f}' | '\u{7f}'..='\u{9f}' | '\u{2028}' | '\u{2029}'))
        || (posix && (unescaped_end('\\') || unescaped_end(';') || command.trim_start().starts_with('^'))) { return false; }
    let escape = if posix { '\\' } else { '`' };
    let (mut quote, mut previous, mut chars) = (None, ' ', command.chars().peekable());
    while let Some(c) = chars.next() {
        match quote {
            Some('\'') if c == '\'' => quote = None,
            Some('\'') => {}
            _ if c == escape => { chars.next(); previous = 'x'; continue; }
            _ if c == '$' && chars.peek() == Some(&'(') => return false,
            _ if c == '`' => return false,
            _ if posix && c == '!' => return false,
            Some(_) if c == '"' => quote = None,
            Some(_) => {}
            None if c == '\'' || c == '"' => quote = Some(c),
            None if c == '#' && (previous.is_whitespace() || matches!(previous, ';' | '|' | '&' | '(' | '<')) => return false,
            None if c == '<' && chars.peek() == Some(&'<') => return false,
            None if c == '@' && matches!(chars.peek(), Some('\'' | '"')) => return false,
            None => {}
        }
        previous = c;
    }
    quote.is_none()
}

#[cfg(test)]
mod tests {
    use super::*;
    use Op::*;
    use Shell::*;

    fn parts(command: &str, shell: Shell) -> Vec<(Option<Op>, String)> {
        split(command, shell).unwrap().into_iter().map(|s| (s.op, s.text)).collect()
    }

    fn words(command: &str, shell: Shell) -> Vec<Vec<String>> {
        split(command, shell).unwrap().into_iter().map(|s| s.words).collect()
    }

    #[test]
    fn operators_split_into_steps() {
        assert_eq!(parts("a && b | c; d", Posix), [(None, "a".into()), (Some(And), "b".into()), (Some(Pipe), "c".into()), (Some(Then), "d".into())]);
        assert_eq!(parts("a || b & c\nd", Posix), [(None, "a".into()), (Some(Or), "b".into()), (Some(Background), "c".into()), (Some(Then), "d".into())]);
        // 빈 줄, 이항 연산자 뒤 개행, 끝의 `;`는 단계가 아니다.
        assert_eq!(parts("\n df -h &&\n  free -m;\n\n uptime;\n", Posix),
            [(None, "df -h".into()), (Some(And), "free -m".into()), (Some(Then), "uptime".into())]);
        assert_eq!(parts("Get-Process | Select-Object -First 5; Get-Date", PowerShell),
            [(None, "Get-Process".into()), (Some(Pipe), "Select-Object -First 5".into()), (Some(Then), "Get-Date".into())]);
    }

    #[test]
    fn quoted_operators_and_escapes_stay_in_one_step() {
        assert_eq!(words("echo 'a; b' \"c && d\" e\\|f", Posix), [["echo", "a; b", "c && d", "e|f"]]);
        assert_eq!(words(r#"echo "it's \"x | y\"" 'say "hi; there"'"#, Posix), [["echo", "it's \"x | y\"", "say \"hi; there\""]]);
        assert_eq!(words(r"find . -name '*.log' -exec rm {} \;", Posix), [["find", ".", "-name", "*.log", "-exec", "rm", "{}", ";"]]);
        assert_eq!(words(r#"echo "a\b" "\$HOME""#, Posix), [["echo", r"a\b", "$HOME"]]);
        assert_eq!(words("ls \\\n -l", Posix), [["ls", "-l"]]);
        // PowerShell의 이스케이프는 백틱이다.
        assert_eq!(words("Write-Output a`;b \"x`\"; y\" 'p | q'", PowerShell), [["Write-Output", "a;b", "x\"; y", "p | q"]]);
        assert_eq!(words("Get-ChildItem C:\\Temp\\a", PowerShell), [["Get-ChildItem", r"C:\Temp\a"]]);
        assert_eq!(words("& 'C:\\x.exe' -v", PowerShell), [["&", r"C:\x.exe", "-v"]]);
    }

    #[test]
    fn redirections_are_marked_and_do_not_split() {
        let segments = split("make 2>&1 >| out.log && cat < in &> all", Posix).unwrap();
        assert_eq!(segments.len(), 2);
        assert!(segments.iter().all(|s| s.redirect));
        assert_eq!(segments[0].words, ["make", "2>&1", ">|", "out.log"]);
        assert!(!split("echo '>'", Posix).unwrap()[0].redirect);
        assert!(split("Get-Process > p.txt", PowerShell).unwrap()[0].redirect);
    }

    #[test]
    fn uncertain_syntax_is_unparsable() {
        for command in ["", "  \n ", "git status $(rm -rf ~)", "echo \"$(id)\"", "echo `id`", "echo \"`id`\"", "diff <(ls a) b", "tee >(cat)",
            "cat <<EOF\nx\nEOF", "cat <<< x", "echo 'open", "echo \"open", "echo x\\", "(cd /; rm x)", "{ ls; }", "if true; then rm x; fi",
            "for f in *; do rm $f; done", "case x in a) ls;; esac", "true; or rm x", "ls # ; rm x", "a &&", "&& a", "a | | b", "a ; ; b",
            "; a", "a |& b", "sleep 1 &", "ls\r\nrm x", "ls\u{1b}[2J", "ls\u{2028}rm x", "! rm x",
            // 리뷰 재현: ANSI-C·로캘 따옴표, fish의 `\'`, 중괄호 확장, 유니코드 공백.
            r"echo $'a\' b' ; rm -rf ~ ; echo 'x\'", "echo $\"x\"; ls", r"echo 'a\' b' ; rm -rf ~ ; echo 'x\'",
            "{rm,-rf,/tmp/x}", "git {-c,core.pager=x,log}", "echo {1..3}", "rm\u{a0}-rf ~", "ls\u{2003}-l"] {
            assert_eq!(split(command, Posix), Err(Unparsable), "{command:?}");
        }
        for command in ["Get-Process | Where-Object { $_.CPU -gt 1 }", "(Get-Date).Year", "Write-Output \"$(Remove-Item x)\"", "@(1,2)",
            "@{a=1}", "@\"\nx\n\"@", "Get-Content < a", "cmd --% /c dir & del x", "'abc\u{2019}; Remove-Item x; \u{2019}'", "Get-Date <# c #>",
            "Write-Output x`", "a ||", "Remove-Item\u{a0}-Recurse\u{a0}C:\\x", "Write-Output\u{3000}X"] {
            assert_eq!(split(command, PowerShell), Err(Unparsable), "{command:?}");
        }
    }

    #[test]
    fn danger_list_flags_steps() {
        let flagged = |command: &str, shell| split(command, shell).unwrap().iter().map(|s| risky(s, shell)).collect::<Vec<_>>();
        assert_eq!(flagged("df -h && /bin/rm -rf /tmp/x | X=1 sudo ls; git push -f", Posix), [false, true, true, true]);
        assert_eq!(flagged("chmod -R 700 a; chmod 700 a; git reset --hard; git log; docker system prune; kubectl get po; mkfs.ext4 /dev/x", Posix),
            [true, false, true, false, true, false, true]);
        assert_eq!(flagged("Get-ChildItem | remove-item; Get-Date; Format-Volume D; iex $s", PowerShell), [false, true, false, true, true]);
        // 리뷰 재현: 앞 리다이렉션, 확장·대입으로 바뀌는 이름, 래퍼, find의 실행 옵션.
        for command in [">/dev/null rm -rf ~", "> out rm -rf ~", "2>&1 rm x", "rm${IFS}-rf${IFS}~", "c=rm; $c -rf ~", "${x@P} -rf ~",
            "GIT_PAGER=x git log", "LD_PRELOAD=/tmp/x.so ls", "r?m x", "/bin/r[m] x", "eval 'rm -rf ~'", "env rm -rf ~", "command rm -rf ~",
            "exec rm x", "xargs rm", "nohup rm x", "time rm x", "timeout 5 rm x", "nice rm x", "doas rm x", "sh -c 'rm x'", "bash -lc 'rm x'",
            "zsh -c x", "noglob rm x", "repeat 2 rm x", "nocorrect rm x", "find . -delete", "find . -exec rm {} +", "find . -execdir rm {} +"] {
            assert!(flagged(command, Posix).iter().any(|risky| *risky), "{command:?}");
        }
        for command in ["&rm C:\\x", "&'Remove-Item' -Recurse C:\\x", "Microsoft.PowerShell.Management\\Remove-Item C:\\x",
            "$c='Remove-Item'; & $c C:\\x", "Get-ChildItem C:\\x | % Delete", "Get-ChildItem | ForEach-Object -MemberName Delete",
            ". $p", "Set-Content a b", "sc a b", "Clear-Content a", "Stop-Service w", "Start-Process x", "C:\\x\\rm.exe y"] {
            assert!(flagged(command, PowerShell).iter().any(|risky| *risky), "{command:?}");
        }
    }

    #[test]
    fn ordinary_commands_still_split_and_are_not_risky() {
        for (command, shell, steps) in [("ls -la", Posix, 1), ("git status", Posix, 1), ("df -h | sort", Posix, 2), ("[ -f a ] && cat a", Posix, 2),
            ("find . -name '*.log'", Posix, 1), ("make 2>&1 > out.log", Posix, 1), ("chmod 644 a", Posix, 1), ("bash script.sh", Posix, 1),
            ("Get-ChildItem C:\\x", PowerShell, 1), ("Get-Process | Select-Object -First 5", PowerShell, 2), ("& 'C:\\x.exe' -v", PowerShell, 1)] {
            let segments = split(command, shell).unwrap();
            assert_eq!(segments.len(), steps, "{command:?}");
            assert!(segments.iter().all(|s| !risky(s, shell)), "{command:?}");
        }
    }

    fn settings(value: serde_json::Value) -> Permissions { Permissions::load(value.as_object().unwrap()) }

    fn verdict(command: &str, shell: Shell, permissions: &Permissions) -> Verdict {
        let segments = split(command, shell).ok();
        classify(command, segments.as_deref(), permissions, "web", shell, true, false)
    }

    #[test]
    fn judgment_table_by_mode() {
        let ask = settings(serde_json::json!({}));
        let read = settings(serde_json::json!({"permissions": {"mode": "readAuto"}}));
        let full = settings(serde_json::json!({"permissions": {"mode": "fullAuto"}}));
        use Verdict::{Allow as A, Ask as Q};
        // (명령, 셸, 확인, 읽기 자동, 전체 자동)
        let table = [
            ("ls -la", Posix, Q, A, A), ("df -h", Posix, Q, A, A), ("free -m", Posix, Q, A, A), ("uptime", Posix, Q, A, A),
            ("ps aux", Posix, Q, A, A), ("cat /var/log/syslog", Posix, Q, A, A), ("tail -n 50 app.log", Posix, Q, A, A),
            ("tail -f app.log", Posix, Q, Q, A), ("git status", Posix, Q, Q, A), ("git log --oneline -5", Posix, Q, Q, A),
            ("git diff --output=x", Posix, Q, Q, A), ("git branch new", Posix, Q, Q, A), ("systemctl status nginx", Posix, Q, A, A),
            ("systemctl start nginx", Posix, Q, Q, A), ("docker ps", Posix, Q, A, A), ("docker logs -f web", Posix, Q, Q, A),
            ("kubectl get pods", Posix, Q, Q, A), ("kubectl apply -f x.yaml", Posix, Q, Q, A), ("journalctl -u nginx", Posix, Q, A, A),
            ("journalctl --vacuum-time=1d", Posix, Q, Q, A), ("date -s 2020-01-01", Posix, Q, Q, A), ("echo $HOME", Posix, Q, Q, A),
            ("df -h | sort", Posix, Q, A, A), ("touch x", Posix, Q, Q, A), ("mkdir x", Posix, Q, Q, A), ("npm install", Posix, Q, Q, A),
            ("python3 -c 'print(1)'", Posix, Q, Q, Q), ("Get-ChildItem C:\\x", PowerShell, Q, A, A), ("Get-Process", PowerShell, Q, A, A),
            ("get-service", PowerShell, Q, A, A), ("Test-Path C:\\x", PowerShell, Q, A, A), ("Get-Content a.log -Wait", PowerShell, Q, Q, A),
            ("ls", PowerShell, Q, A, A), ("gci", PowerShell, Q, A, A), ("cat a.txt", PowerShell, Q, A, A),
            ("Get-ChildItem | Remove-Item", PowerShell, Q, Q, Q), ("Set-Location C:\\x", PowerShell, Q, Q, A),
            ("New-Item x", PowerShell, Q, Q, A), ("Get-Date", PowerShell, Q, A, A), ("Get-Location", PowerShell, Q, A, A),
        ];
        assert!(table.len() >= 40);
        for (command, shell, in_ask, in_read, in_full) in table {
            assert_eq!([verdict(command, shell, &ask), verdict(command, shell, &read), verdict(command, shell, &full)], [in_ask, in_read, in_full], "{command:?}");
        }
    }

    #[test]
    fn bypasses_never_run_in_read_auto() {
        let read = settings(serde_json::json!({"permissions": {"mode": "readAuto"}}));
        for command in ["ls; rm -rf /", "ls && rm x", "ls | xargs rm", "git status $(rm x)", "git status `rm x`", "cat <(rm x)", "ls > /etc/passwd",
            "sudo ls", "env A=1 rm x", "sh -c \"rm x\"", "find . -delete", "find . -exec rm {} +", "git -c core.pager=x log", "sed -i s/a/b/ f",
            "curl -o f url", "ssh h rm x", "ls\nrm x", "cat 'open", "env", "printenv AWS_SECRET_ACCESS_KEY", "cat ~/.aws/credentials", "cat .env",
            "cat ~/.ssh/id_ed25519", "cat ~/.netrc", "cat ~/.kube/config", "cat server.pem", "head tls.key", "GIT_PAGER=x git log", "echo $SECRET"] {
            assert_ne!(verdict(command, Posix, &read), Verdict::Allow, "{command:?}");
        }
        for command in ["Get-ChildItem; Remove-Item x", "iex \"rm x\"", "& { del x }", "ri x", "Get-ChildItem Env:",
            "Get-Content $HOME\\.aws\\credentials", "Get-Content C:\\u\\.ssh\\id_rsa", "Get-ChildItem > out.txt", "&Get-Process"] {
            assert_ne!(verdict(command, PowerShell, &read), Verdict::Allow, "{command:?}");
        }
    }

    #[test]
    fn full_auto_still_asks_for_danger_secrets_and_unparsable() {
        let full = settings(serde_json::json!({"permissions": {"mode": "fullAuto"}}));
        for command in ["rm -rf x", "sudo systemctl stop nginx", "dd if=a of=/dev/sda", "git push --force", "git reset --hard",
            "kubectl delete pod x", "echo $(rm x)", "env", "cat ~/.aws/credentials"] {
            assert_eq!(verdict(command, Posix, &full), Verdict::Ask, "{command:?}");
        }
        for command in ["Remove-Item -Recurse x", "ri x", "iex \"x\"", "Get-ChildItem Env:"] {
            assert_eq!(verdict(command, PowerShell, &full), Verdict::Ask, "{command:?}");
        }
        // 래퍼·인터프리터는 뒤의 명령을 판정할 수 없어 모든 모드에서 묻는다.
        for command in ["stdbuf -o0 rm -rf ~", "busybox rm -rf ~", "ssh db 'rm -rf /data'", "setsid rm x", "flock /tmp/l rm x", "chroot / rm x",
            "unshare rm x", "strace rm x", "watch rm x", "parallel rm ::: x", "nice rm x", "ionice rm x", "script -c 'rm x'", "nohup rm x",
            "python -c 'import os'", "python3 x.py", "perl -e 1", "node -e 1", "ruby -e 1", "php -r 1", "lua -e 1", "awk 'BEGIN{system(\"rm x\")}'",
            "sed -n 'e rm x' f", "sed 's/a/b/w out' f", "bash -c 'rm x'", "sh -c x", "zsh -c x", "eval rm x", "source ./x.sh", ". ./x.sh",
            "> out stdbuf rm x", "/usr/bin/stdbuf rm x"] {
            assert_eq!(verdict(command, Posix, &full), Verdict::Ask, "{command:?}");
        }
        for command in ["pwsh -c x", "powershell -Command x", "cmd /c del x", "powershell.exe -c x"] {
            assert_eq!(verdict(command, PowerShell, &full), Verdict::Ask, "{command:?}");
        }
        // 셸을 모르는 대상은 모든 모드에서 묻는다.
        let segments = split("ls", Posix).unwrap();
        assert_eq!(classify("ls", Some(&segments), &full, "web", Posix, false, true), Verdict::Ask);
    }

    #[test]
    fn secret_reads_ask_even_through_globs_recursion_and_cluster_secrets() {
        let read = settings(serde_json::json!({"permissions": {"mode": "readAuto"}}));
        let full = settings(serde_json::json!({"permissions": {"mode": "fullAuto"}}));
        let groups: [&[&str]; 5] = [
            // 비밀 경로와 일치할 수 있는 글로브
            &["cat ~/.a?s/cred*", "head ~/.s?h/i?_*", "cat *.p?m", "cat ~/.[a]ws/credentials", "cat ~/.ss*/*", "cat ~/.a?s/c*", "cat /proc/self/env*on"],
            // 프로세스 환경 변수
            &["cat /proc/self/environ", "cat /proc/1/cmdline", "ps eww", "ps e", "ps auxe", "ps -E"],
            // 홈·루트를 대상으로 한 재귀 검색
            &["grep -r SECRET ~", "grep -R token /home/u", "grep --recursive x ~/.config", "rg token ~", "find / -name x", "grep -r -A40 \"PRIVATE KEY\" ~"],
            // 클러스터 시크릿
            &["kubectl get secrets -o yaml", "kubectl describe secret x", "kubectl get secret/x", "kubectl get secret x -o yaml"],
            // 자격 파일과 셸 기록(앞 리다이렉션 대상 포함)
            &["cat ~/.git-credentials", "cat ~/.docker/config.json", "cat ~/.config/gh/hosts.yml", "cat ~/.npmrc", "cat ~/.pypirc", "cat ~/.vault-token",
                "cat ~/.bash_history", "tail ~/.zsh_history", "<~/.aws/credentials cat", "cat < ~/.netrc"],
        ];
        for command in groups.concat() {
            assert_ne!(verdict(command, Posix, &read), Verdict::Allow, "{command:?}");
            assert_eq!(verdict(command, Posix, &full), Verdict::Ask, "{command:?}");
        }
        // 컨테이너 환경 변수를 찍는 `docker inspect`는 읽기 표에서 뺐다.
        assert_eq!(verdict("docker inspect web", Posix, &read), Verdict::Ask);
        for command in ["Get-Content $HOME\\.a?s\\cred*", "Get-Content C:\\Users\\u\\.ssh\\*", "Get-Content ~\\.ss*\\*", "Get-ChildItem Env:"] {
            assert_eq!(verdict(command, PowerShell, &full), Verdict::Ask, "{command:?}");
        }
        // 비밀 경로와 일치할 수 없는 글로브와 일반 시스템 정보는 그대로 읽기 자동이다.
        for command in ["ls *.log", "cat /proc/meminfo", "ps aux", "ls ~/projects"] {
            assert_eq!(verdict(command, Posix, &read), Verdict::Allow, "{command:?}");
        }
        // BSD ps의 `-e`는 환경 변수를 보여 로컬 Linux에서만 읽기 자동이다.
        let ps = if cfg!(target_os = "linux") { Verdict::Allow } else { Verdict::Ask };
        assert_eq!(verdict("ps -ef", Posix, &read), ps);
    }

    #[test]
    fn read_table_options_unc_paths_and_bundled_flags_ask() {
        let read = settings(serde_json::json!({"permissions": {"mode": "readAuto"}}));
        for command in ["date -us 2020-01-01", "dmesg -Tc", "tail -fn 10 a.log", "journalctl --vacuum-t=1d", "journalctl -fu nginx", "kubectl get pods -owide -w",
            "docker logs --fol web"] {
            assert_eq!(verdict(command, Posix, &read), Verdict::Ask, "{command:?}");
        }
        for command in ["Test-Path \\\\attacker\\s", "Get-Content \\\\attacker\\s\\x", "Get-ChildItem //host/share",
            "Get-Content Microsoft.PowerShell.Core\\FileSystem::\\\\h\\s\\x"] {
            assert_eq!(verdict(command, PowerShell, &read), Verdict::Ask, "{command:?}");
        }
        assert_eq!(verdict("date -u", Posix, &read), Verdict::Allow);
        assert_eq!(verdict("tail -n 10 a.log", Posix, &read), Verdict::Allow);
        assert_eq!(verdict("Get-Content C:\\logs\\a.log", PowerShell, &read), Verdict::Allow);
    }

    #[test]
    fn rules_follow_deny_ask_allow_order_target_scope_and_survive_reload() {
        let permissions = settings(serde_json::json!({"permissions": {"mode": "readAuto",
            "allow": [{"pattern": "run:kubectl apply *", "target": "web"}, {"pattern": "run:npm test"}, {"pattern": "bad"}, {"pattern": "run:git status *"}],
            "ask": [{"pattern": "run:git log *", "target": "*"}],
            "deny": [{"pattern": "run:rm -rf *", "target": "*"}, {"pattern": "run:kubectl apply -f prod.yaml", "target": "*"}]}}));
        assert_eq!(permissions.mode, Mode::ReadAuto);
        assert_eq!(verdict("kubectl apply -f a.yaml", Posix, &permissions), Verdict::Allow);
        // deny가 allow보다 앞이고, 묶인 명령 안의 조각에도 적용된다.
        assert_eq!(verdict("kubectl apply -f prod.yaml", Posix, &permissions), Verdict::Deny);
        assert_eq!(verdict("ls && rm -rf /tmp/x", Posix, &permissions), Verdict::Deny);
        assert_eq!(verdict("rm -rf $(x)", Posix, &permissions), Verdict::Deny);
        // ask 규칙은 읽기 표보다 앞이다.
        assert_eq!(verdict("git log -5", Posix, &permissions), Verdict::Ask);
        // 끝에 ` *`가 없으면 정확히 같은 단어만 일치한다.
        assert_eq!(verdict("npm test", Posix, &permissions), Verdict::Allow);
        assert_eq!(verdict("npm test --watch", Posix, &permissions), Verdict::Ask);
        // git은 읽기 표에 없고, 사용자가 더한 규칙의 하위 명령까지만 허용한다.
        assert_eq!(verdict("git status -s", Posix, &permissions), Verdict::Allow);
        assert_eq!(verdict("git -C x push", Posix, &permissions), Verdict::Ask);
        assert_eq!(verdict("git -C x status", Posix, &permissions), Verdict::Ask);
        assert_eq!(verdict("git diff", Posix, &permissions), Verdict::Ask);
        // 대상 범위: 다른 대상에는 적용되지 않는다.
        let segments = split("kubectl apply -f a.yaml", Posix).unwrap();
        assert_eq!(classify("kubectl apply -f a.yaml", Some(&segments), &permissions, "db", Posix, true, false), Verdict::Ask);
        // allow 규칙도 연산자가 있는 명령에는 적용하지 않는다.
        assert_eq!(verdict("npm test; ls", Posix, &permissions), Verdict::Ask);
        assert_eq!(settings(serde_json::json!({"permissions": {"mode": "weird"}})).mode, Mode::Ask);
        assert_eq!(settings(serde_json::json!({"permissions": {"mode": "fullAuto"}})).mode, Mode::FullAuto);
    }

    #[test]
    fn remote_targets_know_their_shell_only_from_profile_settings() {
        let read = |profiles: serde_json::Value| settings(serde_json::json!({"permissions": {"mode": "readAuto"}, "profiles": profiles}));
        let judge = |permissions: &Permissions, command: &str| {
            let shell = permissions.shell("web");
            let segments = split(command, shell.unwrap_or(Posix)).ok();
            classify(command, segments.as_deref(), permissions, "web", shell.unwrap_or(Posix), shell.is_some(), true)
        };
        for profiles in [serde_json::json!({}), serde_json::json!({"web": {"shell": "none"}}), serde_json::json!({"web": {}}), serde_json::json!({"db": {"shell": "posix"}})] {
            assert_eq!(judge(&read(profiles.clone()), "df -h"), Verdict::Ask, "{profiles}");
        }
        let posix = read(serde_json::json!({"web": {"shell": "posix"}}));
        assert_eq!(posix.shell("web"), Some(Posix));
        assert_eq!(judge(&posix, "df -h"), Verdict::Allow);
        assert_eq!(judge(&posix, "rm -rf /tmp/x"), Verdict::Ask);
        assert_eq!(judge(&posix, "cat ~/.aws/credentials"), Verdict::Ask);
        let powershell = read(serde_json::json!({"web": {"shell": "powershell"}}));
        assert_eq!(judge(&powershell, "Get-Process"), Verdict::Allow);
        assert_eq!(judge(&powershell, "df -h"), Verdict::Ask);
        assert_eq!(judge(&powershell, "Remove-Item -Recurse x"), Verdict::Ask);
    }

    #[test]
    fn pipes_of_read_commands_run_in_read_auto_and_anything_else_asks() {
        let read = settings(serde_json::json!({"permissions": {"mode": "readAuto"}}));
        for command in ["ps aux | grep x", "df -h | sort -k 5", "cat a.log | grep err | wc -l", "ls -la | head -n 5", "uptime | cut -d , -f 1",
            "journalctl -u nginx | grep fail | cut -d ' ' -f 1"] {
            assert_eq!(verdict(command, Posix, &read), Verdict::Allow, "{command:?}");
        }
        for command in ["ls | xargs rm", "ls | sh", "ps aux | tee out", "cat a | awk '{print}'", "cat a | sed -n 1p", "cat a | python3 -c x",
            "ls | grep x && rm y", "ls | grep x; uptime", "ls | grep x > out", "cat ~/.aws/credentials | grep key", "ls | grep $X",
            "ps aux | sort -o out", "tail -f a | grep x", "env | grep AWS", "ls |& grep x", "diff <(ls a) <(ls b)", "ls | bash -c 'cat'",
            "cat a | grep -r x ~", "git log | head", "ls & grep x"] {
            assert_ne!(verdict(command, Posix, &read), Verdict::Allow, "{command:?}");
        }
        // 원격 대상은 셸을 알아도 파이프를 자동 실행하지 않는다.
        let remote = settings(serde_json::json!({"permissions": {"mode": "readAuto"}, "profiles": {"web": {"shell": "posix"}}}));
        assert_eq!(classify("ps aux | grep x", split("ps aux | grep x", Posix).ok().as_deref(), &remote, "web", Posix, true, true), Verdict::Ask);
        assert_eq!(classify("ps aux", split("ps aux", Posix).ok().as_deref(), &remote, "web", Posix, true, true), Verdict::Allow);
        // allow 규칙은 단일 명령에만 적용한다.
        let rule = settings(serde_json::json!({"permissions": {"allow": [{"pattern": "run:npm test *"}]}}));
        assert_eq!(verdict("npm test | grep fail", Posix, &rule), Verdict::Ask);
    }

    #[test]
    fn powershell_aliases_normalize_and_the_wider_read_table_runs() {
        let read = settings(serde_json::json!({"permissions": {"mode": "readAuto"}}));
        let full = settings(serde_json::json!({"permissions": {"mode": "fullAuto"}}));
        let table = ["Get-ChildItem C:\\x", "Get-Content a.log -Tail 20", "Get-Process", "Get-Service w32time", "Get-Location", "Get-Date",
            "Test-Path C:\\x", "Get-Item C:\\x", "Get-Command git", "Get-Module -ListAvailable", "Get-PSDrive", "Get-Volume", "Get-Disk",
            "Get-NetIPAddress", "Get-NetTCPConnection -State Listen", "Get-ComputerInfo", "Get-HotFix", "Get-WinEvent -LogName System -MaxEvents 10",
            "Get-FileHash a.zip", "Get-Acl C:\\x", "Get-TimeZone", "Get-Uptime", "Get-Process | Sort-Object CPU -Descending | Select-Object -First 5",
            "Get-Service | Where-Object Status -eq Running", "Get-ChildItem | Measure-Object", "Get-Process | Group-Object Company",
            "Select-String -Path a.log -Pattern err", "Get-Process | ConvertTo-Json", "Resolve-Path .", "gci", "ls C:\\x", "dir", "cat a.txt",
            "gc a.txt", "ps", "gps | Select-Object Name", "gsv | ? Status -eq Running", "Get-ChildItem | measure", "sls err a.log", "echo hi"];
        assert!(table.len() >= 20);
        for command in table {
            assert_eq!(verdict(command, PowerShell, &read), Verdict::Allow, "{command:?}");
        }
        // 별칭은 위험 판정에도 정식 이름으로 본다.
        for command in ["ri x", "del x", "rm x", "erase x", "rd x", "kill 1", "sc a b", "iex x", "start x", "Get-ChildItem | ri", "gci | % Delete"] {
            assert_eq!(verdict(command, PowerShell, &read), Verdict::Ask, "{command:?}");
            assert_eq!(verdict(command, PowerShell, &full), Verdict::Ask, "{command:?}");
        }
        // 비밀·외부로 나가는 형태와 스크립트 블록은 묻는다.
        for command in ["Get-Credential", "Get-Secret x", "Get-Clipboard", "cb", "Get-Variable", "gv", "Get-History", "Get-ChildItem Env:",
            "Get-ChildItem Variable:", "Get-Content Variable:x", "Get-Content ~\\.aws\\credentials",
            "Get-ChildItem C:\\Users\\u -Recurse | Select-String password", "gci ~ -r | sls pass"] {
            assert_eq!(verdict(command, PowerShell, &full), Verdict::Ask, "{command:?}");
        }
        for command in ["Get-Content \\\\h\\s\\x", "Get-WmiObject Win32_OperatingSystem", "Get-CimInstance Win32_OperatingSystem", "Get-Process -ComputerName h",
            "Get-Service -cn h", "Get-WinEvent -LogName System -Comp h", "Get-Content a.log -Wait", "Get-Help x -Online", "Get-Process -Cred u",
            "Get-ChildItem HKLM:\\Software", "Get-ChildItem Cert:\\", "Get-ItemProperty HKLM:\\x", "gp x", "Get-Service | Where-Object { $_.Status }",
            "Get-Process | ForEach-Object Kill", "Get-Process | Out-File p.txt", "Get-Process | Stop-Process", "iwr http://x", "curl http://x",
            "Get-Process | Format-Table", "Invoke-RestMethod x", "& gci"] {
            assert_ne!(verdict(command, PowerShell, &read), Verdict::Allow, "{command:?}");
        }
        // 규칙도 별칭을 정식 이름으로 본다.
        let deny = settings(serde_json::json!({"permissions": {"deny": [{"pattern": "run:Remove-Item *"}]}}));
        assert_eq!(verdict("del x", PowerShell, &deny), Verdict::Deny);
    }

    #[test]
    fn allow_rules_and_the_read_table_skip_commands_called_by_path() {
        let rules = settings(serde_json::json!({"permissions": {"mode": "readAuto", "allow": [{"pattern": "run:cat *"}, {"pattern": "run:make build *"}],
            "deny": [{"pattern": "run:rm *"}]}}));
        for command in ["./cat x", "/tmp/x/cat x", "./make build", "./df -h", "/bin/ls", "./ps aux | grep x", "ps aux | ./grep x"] {
            assert_eq!(verdict(command, Posix, &rules), Verdict::Ask, "{command:?}");
        }
        assert_eq!(verdict("cat x", Posix, &rules), Verdict::Allow);
        assert_eq!(verdict("make build", Posix, &rules), Verdict::Allow);
        assert_eq!(verdict("/bin/rm x", Posix, &rules), Verdict::Deny);
        for command in ["& .\\Get-ChildItem.exe", ".\\Get-ChildItem.exe", "C:\\x\\Get-Process.exe", "Microsoft.PowerShell.Management\\Get-ChildItem"] {
            assert_eq!(verdict(command, PowerShell, &rules), Verdict::Ask, "{command:?}");
        }
        assert_eq!(suggestion(split("./cat x", Posix).ok().as_deref(), Posix, true, false), None);
        assert_eq!(suggestion(split(".\\Get-Process", PowerShell).ok().as_deref(), PowerShell, true, false), None);
    }

    #[test]
    fn credential_files_and_hidden_names_ask_in_every_mode() {
        let full = settings(serde_json::json!({"permissions": {"mode": "fullAuto"}}));
        for command in ["cat ~/.config/gcloud/application_default_credentials.json", "cat ~/.config/gcloud/credentials.db", "cat ~/.config/gcloud/ap*",
            "cat ~/.azure/msal_token_cache.json", "cat ~/.cargo/credentials.toml", "cat ~/.terraform.d/credentials.tfrc.json", "cat prod.tfstate",
            "cat vars.tfvars", "cat ~/.pgpass", "cat ~/.my.cnf", "cat ~/.s3cfg", "cat ~/.boto", "cat ~/.claude/.credentials.json", "ls ~/.password-store",
            "cat /etc/shadow"] {
            assert_eq!(verdict(command, Posix, &full), Verdict::Ask, "{command:?}");
        }
        // 다른 명령을 실행하는 래퍼다.
        for command in ["pkexec rm x", "systemd-run rm x", "tmux new rm x", "gdb -ex run x"] {
            assert_eq!(verdict(command, Posix, &full), Verdict::Ask, "{command:?}");
        }
        // 스크립트 블록 로그는 실행한 명령 기록을 담는다.
        assert_eq!(verdict("Get-WinEvent -LogName Microsoft-Windows-PowerShell/Operational", PowerShell, &full), Verdict::Ask);
        // 원격 대상에 POSIX로 적혀 있어도 Windows 셸 이름의 래퍼를 잡는다.
        let remote = settings(serde_json::json!({"permissions": {"mode": "fullAuto"}, "profiles": {"web": {"shell": "posix"}}}));
        for command in ["cmd.exe /c rd /s /q C:\\data", "CMD /c x", "powershell.exe -c x"] {
            assert_eq!(classify(command, split(command, Posix).ok().as_deref(), &remote, "web", Posix, true, true), Verdict::Ask, "{command:?}");
        }
        assert_eq!(verdict("ls $HOME/projects", Posix, &full), Verdict::Allow);
        assert_eq!(verdict("cat ~/notes.txt", Posix, &full), Verdict::Allow);
    }

    #[test]
    fn last_round_read_auto_runs_only_literal_reads_and_full_auto_stops_at_the_lists() {
        let read = settings(serde_json::json!({"permissions": {"mode": "readAuto"}}));
        let full = settings(serde_json::json!({"permissions": {"mode": "fullAuto"}}));
        // 계획 E2E의 즉시 실행 예
        for (command, shell) in [("df -h", Posix), ("Get-Process", PowerShell), ("ps aux | grep nginx", Posix), ("gps | select Name", PowerShell),
            ("cat tokenizer.py", Posix)] {
            let permissions = if command.starts_with("git") { &full } else { &read };
            assert_eq!(verdict(command, shell, permissions), Verdict::Allow, "{command:?}");
        }
        assert_eq!(verdict("echo $PATH", Posix, &full), Verdict::Allow);
        assert_eq!(verdict("cd $HOME/x", Posix, &full), Verdict::Allow);
        // 1. 내용을 읽는 명령의 글로브 2. 재귀 읽기 3. 파이프 뒤에서 파일을 여는 명령
        for command in ["cat *.log", "head -n 5 a?.txt", "grep err logs/*", "wc -l [ab].txt", "grep -r x .", "grep -R x src", "grep --recursive x .",
            "grep -d recurse x .", "grep --directories=recurse x .", "grep -rn todo src", "rg token", "ls | sort --files0-from=-", "ls | wc --files0-from=-",
            "du --files0-from=list", "cat ~/./.aws/credentials", "cat ~//.ssh/id_rsa", "cat /etc/gshadow", "cat /etc/sudoers",
            "cat /etc/ssh/ssh_host_ed25519_key", "cat client_secret.json", "cat ~/.config/gcloud/application_default_credentials.json"] {
            assert_ne!(verdict(command, Posix, &read), Verdict::Allow, "{command:?}");
        }
        for command in ["Get-Content *.log", "Select-String -Path *.txt -Pattern x", "Get-FileHash a*", "Get-ChildItem -Recurse | Select-String x",
            "Get-ChildItem | Get-Content", "gci | gc", "ls | sls x", "Get-ChildItem | Get-FileHash", "Get-ChildItem | Get-Item", "Get-ChildItem | Get-Acl",
            "Get-ChildItem | Get-ChildItem", "Get-ChildItem -Path:HKCU:\\Software", "Get-Content -Path:Cert:\\x", "&pwsh -c x", "& pwsh -c x",
            "&cmd /c del x"] {
            assert_ne!(verdict(command, PowerShell, &read), Verdict::Allow, "{command:?}");
        }
        for command in ["&pwsh -c x", "&cmd /c del x"] {
            assert_eq!(verdict(command, PowerShell, &full), Verdict::Ask, "{command:?}");
        }
        // 5. 원격 PowerShell 대상은 정식 cmdlet 이름만 읽기 표에 맞춘다.
        let remote = settings(serde_json::json!({"permissions": {"mode": "readAuto"}, "profiles": {"web": {"shell": "powershell"}}}));
        let judge = |command: &str| classify(command, split(command, PowerShell).ok().as_deref(), &remote, "web", PowerShell, true, true);
        assert_eq!(judge("Get-Process"), Verdict::Allow);
        assert_eq!(judge("gps"), Verdict::Ask);
        assert_eq!(judge("ls"), Verdict::Ask);
        // 8. 전체 자동의 래퍼 표 추가분
        for command in ["trap 'rm x' EXIT", "alias ls='rm -rf ~'", "git -c alias.st='!rm x' st", "git -calias.x=!y x",
            "tar --checkpoint=1 --checkpoint-action=exec=sh x.tar", "tar -I 'sh -c x' -xf a", "rsync -e 'sh -c x' a b", "rsync --rsh=x a b"] {
            assert_eq!(verdict(command, Posix, &full), Verdict::Ask, "{command:?}");
        }
        for command in ["Set-Alias ls Remove-Item", "New-Alias x y", "forfiles /c x", "conhost cmd"] {
            assert_eq!(verdict(command, PowerShell, &full), Verdict::Ask, "{command:?}");
        }
        // 9. 전체 자동에서 변수 확장으로 숨긴 경로는 알려진 한계다. 읽기 자동은 `$`로 묻는다.
        assert_eq!(verdict("cat ~/.a${z}ws/cr${z}edentials", Posix, &read), Verdict::Ask);
    }

    #[test]
    fn read_table_allows_only_listed_options_and_quoted_patterns() {
        let read = settings(serde_json::json!({"permissions": {"mode": "readAuto"}}));
        let full = settings(serde_json::json!({"permissions": {"mode": "fullAuto"}}));
        // 계획 E2E 즉시 실행 예와 따옴표 안의 패턴·`$`
        for (command, shell) in [("df -h", Posix), ("Get-Process", PowerShell), ("ps aux | grep nginx", Posix), ("gps | select Name", PowerShell),
            ("cat tokenizer.py", Posix), ("grep 'a.*b' f", Posix), ("grep 'error$' f", Posix), ("sls 'a.*' x.txt", PowerShell),
            ("Get-Content a.log | Select-String err", PowerShell), ("Select-String -Path a.log -Pattern 'err.*'", PowerShell), ("ls -la", Posix), ("du -sh .", Posix), ("head -n5 a", Posix), ("grep -A3 -i x f", Posix),
            ("sort -k2 -n f", Posix), ("cat token.rs", Posix), ("cat src/secret/mod.rs", Posix), ("cat docs/password-reset.md", Posix),
            ("Get-ChildItem -Recurse -Filter log", PowerShell), ("docker logs --tail 10 web", Posix), ("systemctl status nginx --no-pager", Posix)] {
            assert_eq!(verdict(command, shell, &read), Verdict::Allow, "{command:?}");
        }
        assert_eq!(verdict("echo $PATH", Posix, &full), Verdict::Allow);
        // 표에 없는 옵션·약어, 따옴표 밖 글로브, 확장되는 `$`, 표에서 뺀 명령
        for command in ["grep --rec x ~", "grep --der x ~", "grep -r x .", "ss -D f", "ss -K", "kubectl get pods --kubeconfig=x", "kubectl get pods",
            "grep a* f", "grep \"$X\" f", "cat \"$HOME/x\"", "wc -5 a", "date -s x", "tail -f a", "du --files0-from=x", "docker -H x ps",
            "systemctl show x", "find . -name x", "dmesg", "netstat -an", "file a", "ls --color=always", "journalctl --file=x"] {
            assert_eq!(verdict(command, Posix, &read), Verdict::Ask, "{command:?}");
        }
        for command in ["Get-Content -Path:*.log", "Get-Content *.log", "Get-ChildItem -Rec", "Get-Process -ComputerName h", "Get-ChildItem | Select-String x",
            "Resolve-Path . | Get-Content", "Get-Content a.log -Wait", "Get-Content \"$env:TEMP\\x\""] {
            assert_eq!(verdict(command, PowerShell, &read), Verdict::Ask, "{command:?}");
        }
        // PowerShell은 따옴표·백틱 안의 와일드카드도 cmdlet이 펼친다.
        for command in ["Get-Content '~\\.a?s\\c*'", "Select-String -Pattern . -Path '~\\.ss?\\i?_*'", "Get-Content ~\\.a`?s\\c`*", "Get-Content 'a*.log'",
            "Select-String -Path 'a*.log' x", "Get-FileHash '*.iso'"] {
            assert_eq!(verdict(command, PowerShell, &read), Verdict::Ask, "{command:?}");
        }
        // T1: 이름·확장자 기준의 자격 파일, 공백이 든 구간, `/etc/passwd`
        for command in ["cat ~/.config/rclone/rclone.conf", "cat winscp.ini", "cat sitemanager.xml", "cat ~/.m2/settings.xml", "cat gradle.properties",
            "cat .htpasswd", "cat a.ppk", "cat b.p12", "cat c.pfx", "cat d.jks", "cat e.keystore", "cat f.kdbx", "cat dbpassword.txt", "cat api_token",
            "cat \"/home/u/My Docs/passwords.txt\"", "cat /etc/shadow", "cat /etc/gshadow", "cat /etc/sudoers", "cat ~/.config/gcloud/ap*"] {
            assert_eq!(verdict(command, Posix, &full), Verdict::Ask, "{command:?}");
        }
        assert_eq!(verdict("ls config/ap*", Posix, &full), Verdict::Allow);
        assert_eq!(verdict("git commit -m \"rotate the token\"", Posix, &full), Verdict::Allow);
        for command in ["cat /etc/passwd", "head -5 f", "tail -20 f", "head -n 5 f"] {
            assert_eq!(verdict(command, Posix, &read), Verdict::Allow, "{command:?}");
        }
        assert_eq!(verdict("head -5x f", Posix, &read), Verdict::Ask);
    }

    #[test]
    fn rules_match_normalized_command_names() {
        let deny = settings(serde_json::json!({"permissions": {"mode": "fullAuto", "deny": [{"pattern": "run:rm *"}, {"pattern": "run:kubectl apply *"},
            {"pattern": "run:Remove-Item *"}]}}));
        for command in ["/bin/rm -rf x", "\\rm x", "\"rm\" x", "'rm' x", "2>/dev/null rm x", "/usr/bin/kubectl apply -f prod.yaml", "ls; /bin/rm x"] {
            assert_eq!(verdict(command, Posix, &deny), Verdict::Deny, "{command:?}");
        }
        for command in ["& Remove-Item x", "&Remove-Item x", "remove-item x", "Microsoft.PowerShell.Management\\Remove-Item x", "& kubectl.exe apply -f x"] {
            assert_eq!(verdict(command, PowerShell, &deny), Verdict::Deny, "{command:?}");
        }
        // 분해 불가 명령도 따옴표·`\`를 뗀 단어로 거부 규칙을 본다.
        assert_eq!(classify("\\rm $(x)", None, &deny, "web", Posix, true, false), Verdict::Deny);
        assert_eq!(verdict("rmdir x", Posix, &deny), Verdict::Ask);
    }

    #[test]
    fn remote_targets_check_both_danger_lists_and_cmd_specials() {
        let full = |shell: &str| settings(serde_json::json!({"permissions": {"mode": "fullAuto"}, "profiles": {"web": {"shell": shell}}}));
        let judge = |permissions: &Permissions, command: &str, remote: bool| {
            let shell = permissions.shell("web").unwrap();
            classify(command, split(command, shell).ok().as_deref(), permissions, "web", shell, true, remote)
        };
        assert_eq!(judge(&full("powershell"), "dd if=/dev/zero of=/dev/sda", true), Verdict::Ask);
        assert_eq!(judge(&full("powershell"), "shred x", true), Verdict::Ask);
        assert_eq!(judge(&full("posix"), "Remove-Item -Recurse x", true), Verdict::Ask);
        // 로컬은 셸을 확실히 알아 그 셸의 목록만 본다.
        assert_eq!(judge(&full("posix"), "Remove-Item -Recurse x", false), Verdict::Allow);
        // R1: POSIX로 판정하는 원격 읽기 자동은 따옴표 안의 cmd.exe 특수 문자도 묻는다.
        let read = settings(serde_json::json!({"permissions": {"mode": "readAuto"}, "profiles": {"web": {"shell": "posix"}}}));
        for command in ["echo 'a & del x'", "echo \"a | b\"", "echo '%PATH%'", "echo 'a ^& b'", "cat 'a>b'"] {
            assert_eq!(judge(&read, command, true), Verdict::Ask, "{command:?}");
            assert_eq!(judge(&read, command, false), Verdict::Allow, "{command:?}");
        }
        assert_eq!(judge(&read, "df -h", true), Verdict::Allow);
    }

    #[test]
    fn reading_settings_never_moves_a_damaged_file_and_falls_back_to_ask() {
        let dir = std::env::temp_dir().join(format!("zxt-permission-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        std::fs::write(&path, "\u{feff}{\"permissions\": {\"mode\": \"fullAuto\"}}").unwrap();
        assert_eq!(Permissions::read(&path).mode, Mode::FullAuto);
        for damaged in ["{\"permissions\": {\"mode\": \"fullAuto\"", "[1]", ""] {
            std::fs::write(&path, damaged).unwrap();
            assert_eq!(Permissions::read(&path), Permissions::default(), "{damaged:?}");
            assert_eq!(std::fs::read_to_string(&path).unwrap(), damaged);
            assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        }
        assert_eq!(Permissions::read(&dir.join("missing.json")), Permissions::default());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn always_allow_suggestions_stop_at_two_tokens_and_skip_launchers() {
        let suggest = |command: &str, shell| suggestion(split(command, shell).ok().as_deref(), shell, true, false);
        assert_eq!(suggest("kubectl get pods -n x", Posix).as_deref(), Some("run:kubectl get *"));
        assert_eq!(suggest("git status -s", Posix).as_deref(), Some("run:git status *"));
        assert_eq!(suggest("uptime", Posix).as_deref(), Some("run:uptime *"));
        assert_eq!(suggest("Get-Process", PowerShell).as_deref(), Some("run:Get-Process *"));
        // 명령 바로 뒤가 옵션이거나 하위 명령이 필요한 명령에 하위 명령이 없으면 명령 전체로 넓어지므로 내지 않는다.
        for command in ["ls -la", "git -C repo status", "kubectl -n prod get pods", "docker -H x ps", "git", "kubectl", "npm"] {
            assert_eq!(suggest(command, Posix), None, "{command:?}");
        }
        assert_eq!(suggest("Get-Process -Name x", PowerShell), None);
        for command in ["python3 x.py", "node a.js", "bash -c ls", "sudo ls", "xargs ls", "env", "rm x", "ls | wc", "ls > a", "echo $A",
            "cat .env", "ssh h ls", "perl -e 1", "pwsh -c x"] {
            assert_eq!(suggest(command, Posix), None, "{command:?}");
        }
        assert_eq!(suggestion(split("ls", Posix).ok().as_deref(), Posix, false, true), None);
    }

    #[test]
    fn closing_fixes_take_only_plain_powershell_values_and_pipe_openers_ask() {
        let read = settings(serde_json::json!({"permissions": {"mode": "readAuto"}}));
        let full = settings(serde_json::json!({"permissions": {"mode": "fullAuto"}}));
        for command in ["Get-Service \u{2013}ComputerName h", "Get-Content C:.env", "Get-Content a,.env", "Get-Content '.env '",
            "Get-Content 'a.log.'", "Get-Content 'a*.log'", "Get-Content a`?.log", "Get-Module -ListAvailable | Get-Content",
            "Get-Process | Select-String x", "Get-ChildItem | Get-FileHash", "Get-Content -Path:.env", "Get-ChildItem -Filter *.log", "Get-Content ...."] {
            assert_eq!(verdict(command, PowerShell, &read), Verdict::Ask, "{command:?}");
        }
        for mode in [&read, &full] {
            assert_eq!(verdict("Get-Content -Path:.env", PowerShell, mode), Verdict::Ask);
        }
        for command in ["date 0101000030", "cat /dev/sda", "head -c 10 /dev/urandom", "tail /dev/tty"] {
            assert_eq!(verdict(command, Posix, &read), Verdict::Ask, "{command:?}");
        }
        for command in ["Get-Process", "gps | select Name", "Get-Content F:\\x\\package.json", "Get-Content a.log | Select-String err",
            "sls 'a.*' x.txt", "Get-ChildItem -Force", "Get-Content ~/a.log", "Get-Content -Path:C:/x/a.log", "Resolve-Path ..\\x\\.."] {
            assert_eq!(verdict(command, PowerShell, &read), Verdict::Allow, "{command:?}");
        }
        for command in ["date +%F", "ps aux | grep nginx", "cat /dev/null", "date -u"] {
            assert_eq!(verdict(command, Posix, &read), Verdict::Allow, "{command:?}");
        }
        let remote = |command: &str| classify(command, split(command, Posix).ok().as_deref(), &read, "web", Posix, true, true);
        assert_eq!(remote("ps -ef"), Verdict::Ask);
        assert_eq!(remote("ps aux"), Verdict::Allow);
    }


    #[test]
    fn mcp_rules_take_a_star_only_after_the_server_boundary() {
        let rules = |pattern: &str| settings(serde_json::json!({"permissions": {"allow": [{"pattern": pattern}]}}));
        for pattern in ["mcp:fx__*", "mcp:fx__echo", "mcp:fx__ec*"] {
            assert_eq!(classify_mcp("mcp__fx__echo", &rules(pattern)), Verdict::Allow, "{pattern:?}");
        }
        for (pattern, tool) in [("mcp:fx*", "mcp__fx__echo"), ("mcp:fx*", "mcp__fxprod__echo"), ("mcp:*", "mcp__fx__echo"), ("mcp:fx", "mcp__fx__echo"),
            ("mcp:__echo", "mcp__fx__echo"), ("mcp:f*__echo", "mcp__fx__echo"), ("mcp:fx__*", "mcp__fxprod__echo")] {
            assert_eq!(classify_mcp(tool, &rules(pattern)), Verdict::Ask, "{pattern:?} {tool:?}");
        }
    }
}
