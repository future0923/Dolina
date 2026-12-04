//! Small text helpers shared by drivers and the window.

/// Tool output kept for display. Older output is dropped from the front.
pub const MAX_TOOL_OUTPUT: usize = 64 * 1024;

/// The first non-empty line, cut to 60 characters: a conversation's title from its first message.
pub fn first_line(text: &str) -> String {
    let line = text.lines().find(|line| !line.trim().is_empty()).unwrap_or_default().trim();
    let mut title: String = line.chars().take(60).collect();
    if line.chars().count() > 60 {
        title.push('…');
    }
    title
}

/// Keep the last `MAX_TOOL_OUTPUT` bytes of tool output.
pub fn tail(mut text: String) -> String {
    if text.len() > MAX_TOOL_OUTPUT {
        let mut cut = text.len() - MAX_TOOL_OUTPUT;
        while !text.is_char_boundary(cut) {
            cut += 1;
        }
        text.replace_range(..cut, "…\n");
    }
    text
}

/// The paths a message refers to with `@path` or `@"quoted path"`, as written.
pub fn file_references(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut rest = text;
    let mut at_start = true;
    while let Some(index) = rest.find('@') {
        let before = &rest[..index];
        let boundary = if before.is_empty() { at_start } else { before.ends_with(char::is_whitespace) };
        let after = &rest[index + 1..];
        at_start = false;
        if !boundary {
            rest = after;
            continue;
        }
        if after.starts_with('"') {
            let mut stream = serde_json::Deserializer::from_str(after).into_iter::<String>();
            if let Some(Ok(path)) = stream.next() {
                let used = stream.byte_offset();
                if !path.is_empty() {
                    found.push(path);
                }
                rest = &after[used..];
                continue;
            }
            rest = after;
            continue;
        }
        let end = after.find(char::is_whitespace).unwrap_or(after.len());
        if end > 0 {
            found.push(after[..end].to_string());
        }
        rest = &after[end..];
    }
    found
}

#[cfg(test)]
mod tests {
    use super::file_references;

    #[test]
    fn references_are_read_as_the_composer_writes_them() {
        assert_eq!(
            file_references("看 @src/main.rs 和 @\"docs/验 收.md\" 以及 a@b.c @"),
            vec!["src/main.rs".to_string(), "docs/验 收.md".to_string()]
        );
        assert_eq!(file_references("@/abs/x.txt"), vec!["/abs/x.txt".to_string()]);
    }
}
