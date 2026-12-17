//! Prefix rules for conversation-local command grants.
//!
//! A rule names the first words of a simple command, for example
//! `ego-browser nodejs`. A request is covered only when every simple command
//! it runs starts with a granted prefix. Scripts whose effect a prefix cannot
//! describe (expansions, substitutions, subshells, file redirections,
//! environment prefixes, background jobs) yield no commands, and the caller
//! falls back to matching the whole command text.

pub(crate) type Words = Vec<String>;

const SHELLS: &[&str] = &["sh", "bash", "zsh", "dash"];

// Programs whose prefix would amount to "run anything": shells, interpreters,
// wrappers that execute their arguments, privilege changes and shell keywords.
const NO_PREFIX: &[&str] = &[
    "sh", "bash", "zsh", "dash", "fish", "ksh", "csh", "tcsh", "env", "sudo", "doas", "su", "exec",
    "eval", "command", "builtin", "source", ".", "xargs", "nohup", "nice", "timeout", "time",
    "watch", "caffeinate", "arch", "python", "python2", "python3", "node", "deno", "bun", "ruby",
    "perl", "php", "lua", "osascript", "pwsh", "powershell", "ssh", "if", "then", "else", "elif",
    "fi", "for", "while", "until", "do", "done", "case", "esac", "function", "select", "[[", "!",
];

/// The simple commands `argv` runs, or `None` when a prefix cannot vouch for it.
pub(crate) fn commands(argv: &[String]) -> Option<Vec<Words>> {
    match argv {
        [] => None,
        [shell, flag, script] if SHELLS.contains(&base(shell)) && matches!(flag.as_str(), "-c" | "-lc" | "-cl") => {
            let commands = parse(script)?;
            (!commands.is_empty()).then_some(commands)
        }
        // A direct argument vector is not interpreted by a shell.
        words => Some(vec![words.to_vec()]),
    }
}

/// The prefixes to offer for `commands`, deduplicated, or `None` when any of
/// them would be too broad to grant.
pub(crate) fn offer(commands: &[Words]) -> Option<Vec<Words>> {
    let mut prefixes: Vec<Words> = Vec::new();
    for words in commands {
        let prefix = prefix(words)?;
        if !prefixes.contains(&prefix) {
            prefixes.push(prefix);
        }
    }
    (!prefixes.is_empty()).then_some(prefixes)
}

pub(crate) fn covers(prefix: &[String], words: &[String]) -> bool {
    !prefix.is_empty() && words.len() >= prefix.len() && words[..prefix.len()] == *prefix
}

pub(crate) fn label(prefixes: &[Words]) -> String {
    prefixes.iter().map(|prefix| format!("{} …", prefix.join(" "))).collect::<Vec<_>>().join("、")
}

/// The prefixes as plain words, for sentences such as "以 cargo test 开头".
pub(crate) fn names(prefixes: &[Words]) -> String {
    prefixes.iter().map(|prefix| prefix.join(" ")).collect::<Vec<_>>().join("、")
}

fn base(program: &str) -> &str {
    program.rsplit('/').next().unwrap_or(program)
}

fn word_like(word: &str) -> bool {
    let mut chars = word.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '-'))
}

fn prefix(words: &[String]) -> Option<Words> {
    let program = words.first()?;
    if program.is_empty() || NO_PREFIX.contains(&base(program)) {
        return None;
    }
    let mut prefix = vec![program.clone()];
    if let Some(sub) = words.get(1).filter(|word| word_like(word)) {
        prefix.push(sub.clone());
        // `npm run test`, `pnpm exec vitest`: the script name is the real subcommand.
        if matches!(sub.as_str(), "run" | "exec" | "x" | "dlx")
            && let Some(name) = words.get(2).filter(|word| word_like(word))
        {
            prefix.push(name.clone());
        }
    }
    Some(prefix)
}

struct Heredoc {
    delimiter: String,
    literal: bool,
    strip_tabs: bool,
}

#[derive(Default)]
struct Parser {
    commands: Vec<Words>,
    words: Words,
    word: Option<String>,
    heredocs: Vec<Heredoc>,
}

impl Parser {
    fn end_word(&mut self) {
        if let Some(word) = self.word.take() {
            self.words.push(word);
        }
    }

    fn end_command(&mut self) -> Option<()> {
        self.end_word();
        let words = std::mem::take(&mut self.words);
        if let Some(first) = words.first() {
            // `NAME=value cmd` changes how the program runs.
            if first.split_once('=').is_some_and(|(name, _)| {
                !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            }) {
                return None;
            }
            self.commands.push(words);
        }
        Some(())
    }

    fn push(&mut self, c: char) {
        self.word.get_or_insert_with(String::new).push(c);
    }
}

fn parse(script: &str) -> Option<Vec<Words>> {
    let chars: Vec<char> = script.chars().collect();
    let mut p = Parser::default();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        match c {
            ' ' | '\t' => p.end_word(),
            '\n' => {
                p.end_command()?;
                i = heredoc_bodies(&chars, i + 1, std::mem::take(&mut p.heredocs))?;
                continue;
            }
            '\\' => match next {
                Some('\n') => i += 1,
                Some(escaped) => {
                    p.push(escaped);
                    i += 1;
                }
                None => return None,
            },
            '\'' => {
                let end = i + 1 + chars[i + 1..].iter().position(|&c| c == '\'')?;
                let word = p.word.get_or_insert_with(String::new);
                word.extend(&chars[i + 1..end]);
                i = end;
            }
            '"' => {
                let word = p.word.get_or_insert_with(String::new);
                i += 1;
                loop {
                    match *chars.get(i)? {
                        '"' => break,
                        '$' | '`' => return None,
                        '\\' if matches!(chars.get(i + 1), Some('"' | '\\' | '$' | '`')) => {
                            word.push(chars[i + 1]);
                            i += 1;
                        }
                        '\\' if chars.get(i + 1) == Some(&'\n') => i += 1,
                        ch => word.push(ch),
                    }
                    i += 1;
                }
            }
            ';' if next != Some(';') => p.end_command()?,
            '&' if next == Some('&') => {
                p.end_command()?;
                i += 1;
            }
            '|' if next == Some('|') => {
                p.end_command()?;
                i += 1;
            }
            '|' if next != Some('&') => p.end_command()?,
            '<' if next == Some('<') && chars.get(i + 2) != Some(&'<') => {
                p.end_word();
                i = heredoc_start(&chars, i + 2, &mut p.heredocs)?;
                continue;
            }
            '>' | '&' => {
                i = redirect(&chars, i, &mut p)?;
                continue;
            }
            '#' if p.word.is_none() => return None,
            '$' | '`' | '(' | ')' | '{' | '}' | '<' | ';' | '|' => return None,
            _ => p.push(c),
        }
        i += 1;
    }
    if !p.heredocs.is_empty() {
        return None;
    }
    p.end_command()?;
    Some(p.commands)
}

// Only redirections that cannot write a file: `2>&1`, `>&2`, `>/dev/null`,
// `2>/dev/null` and `&>/dev/null`. Returns the index after the redirection.
fn redirect(chars: &[char], mut i: usize, p: &mut Parser) -> Option<usize> {
    if chars[i] == '&' {
        if chars.get(i + 1) != Some(&'>') || p.word.is_some() {
            return None;
        }
        i += 1;
    } else if let Some(word) = &p.word {
        if !word.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        p.word = None;
    }
    i += 1;
    if chars.get(i) == Some(&'&') {
        let start = i + 1;
        let end = start + chars[start..].iter().take_while(|c| c.is_ascii_digit()).count();
        return (end > start).then_some(end);
    }
    while matches!(chars.get(i), Some(' ' | '\t')) {
        i += 1;
    }
    let target: String = chars[i..].iter().take_while(|c| !matches!(c, ' ' | '\t' | '\n' | ';' | '|' | '&')).collect();
    (target == "/dev/null").then_some(i + target.chars().count())
}

fn heredoc_start(chars: &[char], mut i: usize, heredocs: &mut Vec<Heredoc>) -> Option<usize> {
    let strip_tabs = chars.get(i) == Some(&'-');
    if strip_tabs {
        i += 1;
    }
    while matches!(chars.get(i), Some(' ' | '\t')) {
        i += 1;
    }
    let (delimiter, literal, end) = match chars.get(i)? {
        quote @ ('\'' | '"') => {
            let end = i + 1 + chars[i + 1..].iter().position(|c| c == quote)?;
            (chars[i + 1..end].iter().collect::<String>(), true, end + 1)
        }
        _ => {
            let len = chars[i..].iter().take_while(|c| c.is_ascii_alphanumeric() || **c == '_').count();
            (chars[i..i + len].iter().collect::<String>(), false, i + len)
        }
    };
    if delimiter.is_empty() || !delimiter.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return None;
    }
    heredocs.push(Heredoc { delimiter, literal, strip_tabs });
    Some(end)
}

// Skip the bodies of the here-documents opened on the previous line. A quoted
// delimiter keeps the body as plain data; an unquoted one would expand it.
fn heredoc_bodies(chars: &[char], mut i: usize, heredocs: Vec<Heredoc>) -> Option<usize> {
    for doc in heredocs {
        loop {
            if i >= chars.len() {
                return None;
            }
            let end = i + chars[i..].iter().position(|&c| c == '\n').unwrap_or(chars.len() - i);
            let line: String = chars[i..end].iter().collect();
            i = end + 1;
            let line = if doc.strip_tabs { line.trim_start_matches('\t') } else { &line };
            if line == doc.delimiter {
                break;
            }
            if !doc.literal && line.contains(['$', '`', '\\']) {
                return None;
            }
        }
    }
    Some(i.min(chars.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn zsh(script: &str) -> Vec<String> {
        vec!["/bin/zsh".into(), "-lc".into(), script.into()]
    }

    fn words(list: &[&str]) -> Words {
        list.iter().map(|word| (*word).to_owned()).collect()
    }

    #[test]
    fn heredoc_scripts_share_one_prefix() {
        let first = commands(&zsh("ego-browser nodejs <<'EOF'\nconst t=await taskSpace(2);console.log($x, `a`)\nEOF")).unwrap();
        let second = commands(&zsh("ego-browser nodejs <<'EOF'\nawait p.click('[data-x=\"y\"]');\nEOF\n")).unwrap();
        assert_eq!(first, vec![words(&["ego-browser", "nodejs"])]);
        assert_eq!(second, first);
        assert_eq!(offer(&first), Some(vec![words(&["ego-browser", "nodejs"])]));
        assert_eq!(label(&offer(&first).unwrap()), "ego-browser nodejs …");
        // An unquoted delimiter expands `$(...)` in the body.
        assert!(commands(&zsh("ego-browser nodejs <<EOF\n$(rm -rf ~)\nEOF")).is_none());
        assert_eq!(commands(&zsh("ego-browser nodejs <<EOF\nconsole.log(1)\nEOF")).unwrap(), first);
        // The command after the body is still checked.
        assert_eq!(
            commands(&zsh("ego-browser nodejs <<'EOF'\nx\nEOF\nrm -rf build")).unwrap(),
            vec![words(&["ego-browser", "nodejs"]), words(&["rm", "-rf", "build"])],
        );
        assert!(commands(&zsh("ego-browser nodejs <<'EOF'\nnever closed")).is_none());
    }

    #[test]
    fn compound_commands_are_split_and_unsafe_syntax_is_rejected() {
        assert_eq!(
            commands(&zsh("cargo test -p dolina 2>&1 | tail -50 && git status --short; ls")).unwrap(),
            vec![
                words(&["cargo", "test", "-p", "dolina"]),
                words(&["tail", "-50"]),
                words(&["git", "status", "--short"]),
                words(&["ls"]),
            ],
        );
        assert_eq!(commands(&zsh("rg -n 'a|b;c' \"x y\" >/dev/null 2>/dev/null")).unwrap(),
            vec![words(&["rg", "-n", "a|b;c", "x y"])]);
        for script in [
            "echo $(whoami)", "echo `id`", "echo \"$HOME\"", "ls $HOME", "FOO=1 cargo test",
            "cargo test > out.txt", "cargo test >> log", "cat < secret", "sleep 1 &", "(cd x && ls)",
            "{ ls; }", "diff <(ls a) <(ls b)", "cat <<< hi", "ls # comment", "ls |& cat", "echo 'open",
        ] {
            assert!(commands(&zsh(script)).is_none(), "{script}");
        }
    }

    #[test]
    fn prefixes_stop_at_options_and_refuse_interpreters() {
        let one = |script: &str| offer(&commands(&zsh(script)).unwrap());
        assert_eq!(one("cargo test -p dolina"), Some(vec![words(&["cargo", "test"])]));
        assert_eq!(one("npm run test -- --watch"), Some(vec![words(&["npm", "run", "test"])]));
        assert_eq!(one("git -C x status"), Some(vec![words(&["git"])]));
        assert_eq!(one("cargo test 2>&1 | tail -5 && cargo test"),
            Some(vec![words(&["cargo", "test"]), words(&["tail"])]));
        for script in ["python3 -c 'print(1)'", "bash -c ls", "sudo ls", "env ls", "xargs rm", "ls && node x.js"] {
            assert_eq!(one(script), None, "{script}");
        }
        assert!(covers(&words(&["cargo", "test"]), &words(&["cargo", "test", "-p", "x"])));
        assert!(!covers(&words(&["cargo", "test"]), &words(&["cargo", "testx"])));
        assert!(!covers(&words(&["cargo", "test"]), &words(&["cargo"])));
        // A direct argument vector is never re-parsed by a shell.
        assert_eq!(commands(&words(&["ls", "$(x)"])).unwrap(), vec![words(&["ls", "$(x)"])]);
    }
}
