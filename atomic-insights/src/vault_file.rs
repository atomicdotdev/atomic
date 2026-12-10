//! Reading a vault markdown file: its front matter and its body.

const FENCE: &str = "---";

/// A file's front matter and the text after it. A file with no front matter
/// is all body. Line endings may be `\n` or `\r\n`.
pub fn split_front_matter(content: &str) -> (&str, &str) {
    let mut lines = content.split_inclusive('\n');
    if lines.next().map(str::trim_end) != Some(FENCE) {
        return ("", content);
    }
    let front_start = content.find('\n').map_or(content.len(), |at| at + 1);
    let mut offset = front_start;
    for line in lines {
        if line.trim_end() == FENCE {
            return (
                &content[front_start..offset],
                &content[offset + line.len()..],
            );
        }
        offset += line.len();
    }
    ("", content)
}

/// The value of a top-level `key: value` line of front matter, without the
/// quotes YAML allows around it. When a key repeats, the last line wins, as
/// it does where the vault itself reads the file.
pub fn scalar<'a>(front_matter: &'a str, key: &str) -> Option<&'a str> {
    front_matter
        .lines()
        .filter_map(|line| {
            let value = line.strip_prefix(key)?.strip_prefix(':')?.trim();
            let value = value
                .strip_prefix('"')
                .and_then(|inner| inner.strip_suffix('"'))
                .or_else(|| {
                    value
                        .strip_prefix('\'')
                        .and_then(|inner| inner.strip_suffix('\''))
                })
                .unwrap_or(value);
            (!value.is_empty()).then_some(value)
        })
        .next_back()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_front_matter_from_the_body() {
        let (front, body) = split_front_matter("---\nstatus: done\ntitle: A\n---\n# Body\n");

        assert_eq!(front, "status: done\ntitle: A\n");
        assert_eq!(body, "# Body\n");
    }

    #[test]
    fn a_file_without_front_matter_is_all_body() {
        assert_eq!(split_front_matter("{\"a\":1}\n"), ("", "{\"a\":1}\n"));
        assert_eq!(split_front_matter("---\n---\nbody"), ("", "body"));
        // An opening fence that never closes is not front matter.
        assert_eq!(
            split_front_matter("---\nstatus: x\n"),
            ("", "---\nstatus: x\n")
        );
    }

    #[test]
    fn accepts_windows_line_endings_and_a_fence_that_ends_the_file() {
        let (front, body) = split_front_matter("---\r\nstatus: done\r\n---\r\nbody\r\n");
        assert_eq!(scalar(front, "status"), Some("done"));
        assert_eq!(body, "body\r\n");

        let (front, body) = split_front_matter("---\nstatus: done\n---");
        assert_eq!(scalar(front, "status"), Some("done"));
        assert_eq!(body, "");
    }

    #[test]
    fn a_repeated_key_takes_its_last_value() {
        assert_eq!(
            scalar("status: backlog\nstatus: done\n", "status"),
            Some("done")
        );
    }

    #[test]
    fn reads_a_scalar_with_or_without_quotes() {
        let front = "id: ATOM-1\nstatus: \"needs-review\"\nstatus_note: no\nempty:\n";

        assert_eq!(scalar(front, "status"), Some("needs-review"));
        assert_eq!(scalar(front, "id"), Some("ATOM-1"));
        assert_eq!(scalar(front, "empty"), None);
        assert_eq!(scalar(front, "missing"), None);
    }
}
