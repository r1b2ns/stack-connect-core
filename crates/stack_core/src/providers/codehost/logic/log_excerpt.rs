//! The last lines of a CI log worth showing: timestamps, colors, section
//! markers and group lines removed.

/// Lines an excerpt keeps.
pub(crate) const LINES: usize = 20;
/// Longer lines are cut (minified output, an encoded file).
const MAX_LINE_CHARS: usize = 400;

/// The last 20 meaningful lines of `log`, each of at most 400 characters;
/// `None` when nothing is left. Understands the logs of the three hosts.
#[uniffi::export]
pub fn code_log_excerpt(log: String) -> Option<String> {
    tail(&log, LINES)
}

fn tail(log: &str, lines: usize) -> Option<String> {
    let mut kept: Vec<String> = log
        .split('\n')
        .rev()
        .filter_map(clean)
        .take(lines)
        .collect();
    kept.reverse();
    (!kept.is_empty()).then(|| kept.join("\n"))
}

/// `line` without its noise; `None` when nothing is left.
fn clean(line: &str) -> Option<String> {
    // A carriage return rewrites the line (progress output, GitLab's section
    // markers): what was written last counts.
    let line = match line.rsplit_once('\r') {
        Some((before, after)) if after.trim().is_empty() => before,
        Some((_, after)) => after,
        None => line,
    };
    let line = without_section_markers(&without_colors(line));
    let line = without_timestamp(&line);
    if ["##[group]", "##[endgroup]", "##[section]"]
        .iter()
        .any(|marker| line.starts_with(marker))
    {
        return None;
    }
    let mut line = line;
    for marker in [
        "##[error]",
        "##[warning]",
        "##[command]",
        "##[debug]",
        "##[notice]",
    ] {
        line = line.strip_prefix(marker).unwrap_or(line);
    }
    let line = line.trim();
    if line.is_empty() {
        return None;
    }
    Some(match line.char_indices().nth(MAX_LINE_CHARS) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None => line.to_string(),
    })
}

/// Without the ANSI sequences `ESC [ … letter`.
fn without_colors(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(start) = rest.find("\u{1b}[") {
        out.push_str(&rest[..start]);
        let sequence = &rest[start + 2..];
        let end = sequence
            .find(|c: char| !(c.is_ascii_digit() || matches!(c, ';' | '?')))
            .unwrap_or(sequence.len());
        rest = match sequence[end..].chars().next() {
            Some(last) if last.is_ascii_alphabetic() => &sequence[end + 1..],
            _ => &sequence[end..],
        };
    }
    out.push_str(rest);
    out
}

/// Without GitLab's `section_start:1700000000:name[collapsed=true]`.
fn without_section_markers(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(start) = rest.find("section_") {
        let marker = &rest[start..];
        let end = ["section_start:", "section_end:"]
            .iter()
            .find_map(|prefix| marker.strip_prefix(prefix))
            .and_then(|after| after.split_once(':'))
            .filter(|(time, _)| !time.is_empty() && time.bytes().all(|b| b.is_ascii_digit()))
            .map(|(_, name)| {
                name.find(|c: char| {
                    !(c.is_ascii_alphanumeric()
                        || matches!(c, '_' | '-' | '[' | ']' | '=' | ',' | '.'))
                })
                .map_or("", |end| &name[end..])
            });
        match end {
            Some(after) => {
                out.push_str(&rest[..start]);
                rest = after;
            }
            None => {
                let next = start + "section_".len();
                out.push_str(&rest[..next]);
                rest = &rest[next..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Without a leading `2026-12-01T10:00:00.1234567Z `.
fn without_timestamp(line: &str) -> &str {
    const SHAPE: &[u8] = b"0000-00-00T00:00:00";
    let line = line.strip_prefix('\u{feff}').unwrap_or(line);
    let bytes = line.as_bytes();
    let has_shape = bytes.len() > SHAPE.len()
        && SHAPE.iter().zip(bytes).all(|(shape, byte)| match shape {
            b'0' => byte.is_ascii_digit(),
            other => byte == other,
        });
    if !has_shape {
        return line;
    }
    let rest = &line[SHAPE.len()..];
    let rest = match rest.strip_prefix('.') {
        Some(fraction) => fraction.trim_start_matches(|c: char| c.is_ascii_digit()),
        None => rest,
    };
    match rest.strip_prefix('Z') {
        Some(rest) => rest.strip_prefix(' ').unwrap_or(rest),
        None => line,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn noise_goes_and_the_message_stays() {
        for (line, expected) in [
            (
                "2026-12-01T10:00:00.1234567Z \u{1b}[31merror:\u{1b}[0m no such module",
                Some("error: no such module"),
            ),
            (
                "\u{feff}2026-12-01T10:00:00Z ##[error]Process completed with exit code 65.",
                Some("Process completed with exit code 65."),
            ),
            ("##[group]Run tests", None),
            ("2026-12-01T10:00:00Z ##[endgroup]", None),
            (
                "section_start:1700000000:build[collapsed=true]\r\u{1b}[0KBuilding",
                Some("Building"),
            ),
            ("section_end:1700000000:build\r\u{1b}[0K", None),
            ("50%\r100%", Some("100%")),
            ("done\r", Some("done")),
            ("see section_start docs", Some("see section_start docs")),
            ("2026-12-01 a day", Some("2026-12-01 a day")),
            ("broken \u{1b}[", Some("broken")),
            ("   ", None),
        ] {
            assert_eq!(clean(line).as_deref(), expected, "{line:?}");
        }
    }

    #[test]
    fn only_the_last_lines_are_kept() {
        let log: String = (0..50).map(|n| format!("line {n}\n\n")).collect();
        let excerpt = code_log_excerpt(log).unwrap();
        let lines: Vec<_> = excerpt.split('\n').collect();
        assert_eq!(lines.len(), LINES);
        assert_eq!((lines[0], lines[LINES - 1]), ("line 30", "line 49"));
        assert_eq!(
            code_log_excerpt("##[group]Run x\n##[endgroup]\n".into()),
            None
        );
    }

    #[test]
    fn a_long_line_is_cut_on_a_character() {
        let excerpt = code_log_excerpt("é".repeat(1_000)).unwrap();
        assert_eq!(excerpt.chars().count(), MAX_LINE_CHARS + 1);
        assert!(excerpt.ends_with('…'));
    }
}
