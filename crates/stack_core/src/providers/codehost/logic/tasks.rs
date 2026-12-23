//! The task list of a Markdown body (`- [ ]`, `- [x]`), outside its code
//! blocks.

use crate::providers::codehost::model::issues::CodeTaskProgress;

/// The deepest a task is drawn.
const MAX_DEPTH: u32 = 3;

/// A piece of a body: Markdown, or one task to draw as a checkbox.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum CodeTaskListSegment {
    Markdown {
        text: String,
    },
    Task {
        /// Its position among the tasks of the body, from 0.
        index: u32,
        text: String,
        is_done: bool,
        /// From 0 to 3.
        depth: u32,
    },
}

/// The tasks done of `markdown`; `None` when it has none.
#[uniffi::export]
pub fn code_task_progress(markdown: String) -> Option<CodeTaskProgress> {
    progress(&markdown)
}

pub(crate) fn progress(markdown: &str) -> Option<CodeTaskProgress> {
    let mut progress = CodeTaskProgress {
        completed: 0,
        total: 0,
    };
    for (_, task) in lines(markdown) {
        if let Some(is_done) = task {
            progress.total = progress.total.saturating_add(1);
            progress.completed = progress.completed.saturating_add(u32::from(is_done));
        }
    }
    (progress.total > 0).then_some(progress)
}

/// `markdown` cut at its tasks, in order.
#[uniffi::export]
pub fn code_task_list_segments(markdown: String) -> Vec<CodeTaskListSegment> {
    let mut segments = Vec::new();
    let mut pending: Vec<&str> = Vec::new();
    let mut index = 0;
    let flush = |pending: &mut Vec<&str>, segments: &mut Vec<CodeTaskListSegment>| {
        let text = pending.join("\n");
        pending.clear();
        if !text.trim().is_empty() {
            segments.push(CodeTaskListSegment::Markdown { text });
        }
    };
    for (line, task) in lines(&markdown) {
        let Some(is_done) = task else {
            pending.push(line);
            continue;
        };
        flush(&mut pending, &mut segments);
        let content = line.trim_start_matches([' ', '\t']);
        let indent = line[..line.len() - content.len()]
            .bytes()
            .fold(0u32, |width, b| {
                width.saturating_add(if b == b'\t' { 4 } else { 1 })
            });
        // "- [x]" is five ASCII characters.
        let text = content.get(5..).unwrap_or_default().trim().to_string();
        segments.push(CodeTaskListSegment::Task {
            index,
            text,
            is_done,
            depth: (indent / 2).min(MAX_DEPTH),
        });
        index += 1;
    }
    flush(&mut pending, &mut segments);
    segments
}

/// `markdown` with its task at `index` checked, or unchecked, and nothing
/// else changed; `None` when it has no such task.
#[uniffi::export]
pub fn code_task_list_toggling(markdown: String, index: u32) -> Option<String> {
    let mut current = 0;
    let mut toggled = false;
    let changed: Vec<String> = lines(&markdown)
        .map(|(line, task)| {
            let Some(is_done) = task else {
                return line.to_string();
            };
            current += 1;
            if current - 1 != index {
                return line.to_string();
            }
            toggled = true;
            // The first bracket of a task's line opens its own box.
            let (before, after) = line.split_at(line.find('[').unwrap_or(0));
            let mark = if is_done { "[ ]" } else { "[x]" };
            format!("{before}{mark}{}", after.get(3..).unwrap_or_default())
        })
        .collect();
    toggled.then(|| changed.join("\n"))
}

/// The lines of `markdown`, each with whether it is a task, and done.
fn lines(markdown: &str) -> impl Iterator<Item = (&str, Option<bool>)> {
    let mut in_code = false;
    markdown.split('\n').map(move |line| {
        let content = line.trim();
        if content.starts_with("```") || content.starts_with("~~~") {
            in_code = !in_code;
            return (line, None);
        }
        (line, task_state(content).filter(|_| !in_code))
    })
}

fn task_state(line: &str) -> Option<bool> {
    let item = ["- ", "* ", "+ "]
        .iter()
        .find_map(|bullet| line.strip_prefix(bullet))?;
    match item.get(..3)? {
        "[ ]" => Some(false),
        "[x]" | "[X]" => Some(true),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BODY: &str = "Intro\n- [x] one\n  * [X] two\n+ [ ] three\n\t\t\t- [ ] nested\n- plain\n```\n- [ ] in code\n```\n[ ] not an item";

    #[test]
    fn tasks_outside_code_are_counted() {
        assert_eq!(
            code_task_progress(BODY.into()),
            Some(CodeTaskProgress {
                completed: 2,
                total: 4
            })
        );
        assert_eq!(code_task_progress("No tasks here".into()), None);
        assert_eq!(code_task_progress("- é".into()), None);
    }

    #[test]
    fn a_body_is_cut_at_its_tasks() {
        let task = |index, text: &str, is_done, depth| CodeTaskListSegment::Task {
            index,
            text: text.into(),
            is_done,
            depth,
        };
        let markdown = |text: &str| CodeTaskListSegment::Markdown { text: text.into() };
        assert_eq!(
            code_task_list_segments(BODY.into()),
            [
                markdown("Intro"),
                task(0, "one", true, 0),
                task(1, "two", true, 1),
                task(2, "three", false, 0),
                task(3, "nested", false, 3),
                markdown("- plain\n```\n- [ ] in code\n```\n[ ] not an item"),
            ]
        );
    }

    #[test]
    fn toggling_rewrites_only_its_box() {
        let toggled = code_task_list_toggling(BODY.into(), 1).unwrap();
        assert_eq!(toggled, BODY.replace("* [X] two", "* [ ] two"));
        let toggled = code_task_list_toggling("- [ ] use [ ] and [x]\r\n".into(), 0).unwrap();
        assert_eq!(toggled, "- [x] use [ ] and [x]\r\n");
        assert_eq!(code_task_list_toggling(BODY.into(), 4), None);
    }

    #[test]
    fn unchecking_leaves_a_box_in_the_text_alone() {
        let toggled = code_task_list_toggling("- [X] keep [x]".into(), 0).unwrap();
        assert_eq!(toggled, "- [ ] keep [x]");
        let toggled = code_task_list_toggling("- [x] keep [X]".into(), 0).unwrap();
        assert_eq!(toggled, "- [ ] keep [X]");
    }
}
