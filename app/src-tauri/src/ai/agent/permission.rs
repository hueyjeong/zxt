//! 명령 원문을 연산자 단위 조각으로 나눈다. 카드의 단계 표시와 자동 실행 판정이 함께 쓴다.
//! 해석이 확실하지 않은 구문은 모두 `Unparsable`이다. 판정 쪽은 이를 확인 대상으로 다룬다.

use serde::Serialize;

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

struct Scan<'a> {
    command: &'a str,
    segments: Vec<Segment>,
    op: Option<Op>,
    start: usize,
    words: Vec<String>,
    word: Option<String>,
    redirect: bool,
}

impl Scan<'_> {
    fn end_word(&mut self) {
        if let Some(word) = self.word.take() { self.words.push(word); }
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
        if words.first().is_none_or(|first| RESERVED.contains(&first.as_str()))
            || words.iter().any(|word| word == "--%") { return Err(Unparsable); }
        self.segments.push(Segment { op: self.op, text: text.into(), words, redirect: self.redirect });
        self.redirect = false;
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
    let mut scan = Scan { command, segments: Vec::new(), op: None, start: 0, words: Vec::new(), word: None, redirect: false };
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
                        c => scan.word().push(c),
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
            c => scan.word().push(c),
        }
        i += 1;
    }
    scan.cut(command.len(), None, false, command.len())?;
    if scan.segments.is_empty() { return Err(Unparsable); }
    Ok(scan.segments)
}

/// 위험 목록(계획 W9a)에 걸리는 조각이면 참이다.
pub(super) fn risky(segment: &Segment, shell: Shell) -> bool {
    if shell == Shell::PowerShell {
        return segment.words.iter().any(|word| {
            let word = word.to_ascii_lowercase();
            word.starts_with("format-") || matches!(word.as_str(), "remove-item" | "rm" | "del" | "ri" | "rd" | "rmdir" | "erase"
                | "iex" | "invoke-expression" | "clear-disk" | "stop-computer" | "restart-computer" | "stop-process" | "kill" | "spps")
        });
    }
    let mut words = segment.words.iter().map(String::as_str).skip_while(|word| word.contains('='));
    let Some(name) = words.next() else { return false };
    let name = name.rsplit('/').next().unwrap_or(name);
    let rest: Vec<&str> = words.collect();
    let has = |word: &str| rest.contains(&word);
    match name {
        "rm" | "rmdir" | "dd" | "shred" | "truncate" | "kill" | "pkill" | "shutdown" | "reboot" | "sudo" => true,
        "chmod" | "chown" => rest.iter().any(|word| *word == "--recursive" || (word.starts_with('-') && !word.starts_with("--") && word.contains('R'))),
        "systemctl" => has("stop") || has("restart") || has("disable"),
        "git" => (has("push") && rest.iter().any(|word| *word == "-f" || word.starts_with("--force")))
            || (has("reset") && has("--hard")) || has("clean"),
        "docker" => has("rm") || has("rmi") || (has("system") && has("prune")),
        "kubectl" => has("delete"),
        "terraform" => has("apply") || has("destroy"),
        _ => name.starts_with("mkfs"),
    }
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
            "; a", "a |& b", "sleep 1 &", "ls\r\nrm x", "ls\u{1b}[2J", "ls\u{2028}rm x", "! rm x"] {
            assert_eq!(split(command, Posix), Err(Unparsable), "{command:?}");
        }
        for command in ["Get-Process | Where-Object { $_.CPU -gt 1 }", "(Get-Date).Year", "Write-Output \"$(Remove-Item x)\"", "@(1,2)",
            "@{a=1}", "@\"\nx\n\"@", "Get-Content < a", "cmd --% /c dir & del x", "'abc\u{2019}; Remove-Item x; \u{2019}'", "Get-Date <# c #>",
            "Write-Output x`", "a ||"] {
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
    }
}
