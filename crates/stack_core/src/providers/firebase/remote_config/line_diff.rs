//! A line diff: Myers' O((N+M)·D) algorithm on the lines left once the
//! common head and tail are set aside, in hunks with three lines of context
//! like `git diff`.

use std::collections::HashMap;

/// The most edits searched for; memory grows with its square. Past it the
/// changed middle is shown as removed then added: still correct, only not the
/// shortest.
const MAX_EDIT_DISTANCE: usize = 1_000;
const CONTEXT_LINES: usize = 3;

/// A run of changed lines with their context.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct TextDiffHunk {
    /// First line of the hunk in the older text, from 1. When the hunk has no
    /// line of that text, the line before it (0 at the top), as git does.
    pub old_start: u32,
    pub old_count: u32,
    pub new_start: u32,
    pub new_count: u32,
    pub lines: Vec<TextDiffLine>,
}

/// One line of a [`TextDiffHunk`].
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct TextDiffLine {
    pub kind: TextDiffLineKind,
    /// Its number in the older text, from 1; `None` for an added line.
    pub old_number: Option<u32>,
    /// Its number in the newer text; `None` for a removed line.
    pub new_number: Option<u32>,
    /// Without its line break.
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum TextDiffLineKind {
    Context,
    Removed,
    Added,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Edit {
    /// The same line: index in old, index in new.
    Equal(usize, usize),
    /// A line of old removed.
    Delete(usize),
    /// A line of new added.
    Insert(usize),
}

/// The lines of `text` without their breaks (`\n` or `\r\n`). A final line
/// break does not make an empty last line.
pub(super) fn lines(text: &str) -> Vec<&str> {
    if text.is_empty() {
        return Vec::new();
    }
    let mut lines: Vec<&str> = text
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect();
    if lines.last() == Some(&"") {
        lines.pop();
    }
    lines
}

/// The changes from `old` to `new`; empty when the lines are the same.
pub(super) fn diff(old: &[&str], new: &[&str]) -> Vec<TextDiffHunk> {
    hunks(
        &edit_script(old, new, MAX_EDIT_DISTANCE),
        old,
        new,
        CONTEXT_LINES,
    )
}

/// The edits turning `old` into `new`, in order.
fn edit_script(old: &[&str], new: &[&str], max_distance: usize) -> Vec<Edit> {
    // Lines as integers: comparisons stay cheap.
    let mut ids: HashMap<&str, usize> = HashMap::new();
    let mut intern = |line| {
        let next = ids.len();
        *ids.entry(line).or_insert(next)
    };
    let a: Vec<usize> = old.iter().map(|line| intern(*line)).collect();
    let b: Vec<usize> = new.iter().map(|line| intern(*line)).collect();

    let prefix = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let (rest_a, rest_b) = (&a[prefix..], &b[prefix..]);
    let suffix = rest_a
        .iter()
        .rev()
        .zip(rest_b.iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let middle_a = &rest_a[..rest_a.len() - suffix];
    let middle_b = &rest_b[..rest_b.len() - suffix];

    let middle = myers(middle_a, middle_b, max_distance).unwrap_or_else(|| {
        (0..middle_a.len())
            .map(Edit::Delete)
            .chain((0..middle_b.len()).map(Edit::Insert))
            .collect()
    });
    let mut edits: Vec<Edit> = (0..prefix).map(|i| Edit::Equal(i, i)).collect();
    edits.extend(middle.into_iter().map(|edit| match edit {
        Edit::Equal(x, y) => Edit::Equal(x + prefix, y + prefix),
        Edit::Delete(x) => Edit::Delete(x + prefix),
        Edit::Insert(y) => Edit::Insert(y + prefix),
    }));
    edits.extend((0..suffix).map(|i| Edit::Equal(a.len() - suffix + i, b.len() - suffix + i)));
    edits
}

/// The furthest x reached on each diagonal `k = x - y` of `-bound..=bound`.
#[derive(Clone)]
struct Diagonals {
    bound: isize,
    reached: Vec<isize>,
}

impl Diagonals {
    fn new(bound: isize) -> Self {
        Self {
            bound,
            reached: vec![0; usize::try_from(2 * bound + 1).unwrap_or(0)],
        }
    }

    fn index(&self, k: isize) -> usize {
        usize::try_from(k + self.bound).unwrap_or(0)
    }

    fn get(&self, k: isize) -> isize {
        self.reached.get(self.index(k)).copied().unwrap_or(0)
    }

    fn set(&mut self, k: isize, x: isize) {
        let index = self.index(k);
        if let Some(slot) = self.reached.get_mut(index) {
            *slot = x;
        }
    }

    /// Only the diagonals step `d` reads, to keep the trace small.
    fn around(&self, d: isize) -> Self {
        let bound = d + 1;
        Self {
            bound,
            reached: (-bound..=bound).map(|k| self.get(k)).collect(),
        }
    }

    /// Whether step `d` gets to diagonal `k` from the one above: an insertion.
    fn comes_from_above(&self, d: isize, k: isize) -> bool {
        k == -d || (k != d && self.get(k - 1) < self.get(k + 1))
    }
}

/// Myers' greedy shortest edit script, or `None` past `max_distance` edits.
fn myers(a: &[usize], b: &[usize], max_distance: usize) -> Option<Vec<Edit>> {
    let signed = |len: usize| isize::try_from(len).unwrap_or(isize::MAX);
    let at = |list: &[usize], i: isize| usize::try_from(i).ok().and_then(|i| list.get(i).copied());
    let (n, m) = (signed(a.len()), signed(b.len()));
    let limit = signed((a.len() + b.len()).min(max_distance));
    let mut reached = Diagonals::new(limit + 1);
    // trace[d]: what was reached before step d.
    let mut trace = Vec::new();

    for d in 0..=limit {
        trace.push(reached.around(d));
        let mut k = -d;
        while k <= d {
            let mut x = if reached.comes_from_above(d, k) {
                reached.get(k + 1)
            } else {
                reached.get(k - 1) + 1
            };
            while x < n && x - k < m && at(a, x) == at(b, x - k) {
                x += 1;
            }
            reached.set(k, x);
            if x >= n && x - k >= m {
                return Some(backtrack(&trace, n, m));
            }
            k += 2;
        }
    }
    None
}

fn backtrack(trace: &[Diagonals], n: isize, m: isize) -> Vec<Edit> {
    // Every position below is at least 0 where it is used as an index.
    let index = |i: isize| usize::try_from(i).unwrap_or(0);
    let mut edits = Vec::new();
    let (mut x, mut y) = (n, m);
    for (step, reached) in trace.iter().enumerate().rev() {
        let d = reached.bound - 1;
        let k = x - y;
        let previous_k = if reached.comes_from_above(d, k) {
            k + 1
        } else {
            k - 1
        };
        let previous_x = reached.get(previous_k);
        let previous_y = previous_x - previous_k;
        while x > previous_x && y > previous_y && x > 0 && y > 0 {
            edits.push(Edit::Equal(index(x - 1), index(y - 1)));
            x -= 1;
            y -= 1;
        }
        if step > 0 {
            edits.push(if x == previous_x {
                Edit::Insert(index(y - 1))
            } else {
                Edit::Delete(index(x - 1))
            });
        }
        (x, y) = (previous_x, previous_y);
    }
    edits.reverse();
    edits
}

/// The changes of `edits` with `context` lines around them, merged when their
/// contexts touch.
fn hunks(edits: &[Edit], old: &[&str], new: &[&str], context: usize) -> Vec<TextDiffHunk> {
    let lines: Vec<TextDiffLine> = edits
        .iter()
        .map(|edit| {
            let text = |side: &[&str], i: usize| side.get(i).copied().unwrap_or("").to_string();
            match *edit {
                Edit::Equal(x, y) => TextDiffLine {
                    kind: TextDiffLineKind::Context,
                    old_number: Some(count(x + 1)),
                    new_number: Some(count(y + 1)),
                    text: text(new, y),
                },
                Edit::Delete(x) => TextDiffLine {
                    kind: TextDiffLineKind::Removed,
                    old_number: Some(count(x + 1)),
                    new_number: None,
                    text: text(old, x),
                },
                Edit::Insert(y) => TextDiffLine {
                    kind: TextDiffLineKind::Added,
                    old_number: None,
                    new_number: Some(count(y + 1)),
                    text: text(new, y),
                },
            }
        })
        .collect();

    // Ranges of `lines` to show, end excluded.
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    for (i, _) in lines
        .iter()
        .enumerate()
        .filter(|(_, line)| line.kind != TextDiffLineKind::Context)
    {
        let start = i.saturating_sub(context);
        let end = (i + context + 1).min(lines.len());
        match ranges.last_mut() {
            Some(last) if start <= last.1 => last.1 = end,
            _ => ranges.push((start, end)),
        }
    }

    let (mut old_before, mut new_before, mut shown) = (0, 0, 0);
    ranges
        .into_iter()
        .map(|(start, end)| {
            let sides = |range: &[TextDiffLine]| {
                (
                    count(range.iter().filter(|l| l.old_number.is_some()).count()),
                    count(range.iter().filter(|l| l.new_number.is_some()).count()),
                )
            };
            let skipped = sides(&lines[shown..start]);
            old_before += skipped.0;
            new_before += skipped.1;
            let (old_count, new_count) = sides(&lines[start..end]);
            let hunk = TextDiffHunk {
                old_start: old_before + u32::from(old_count > 0),
                old_count,
                new_start: new_before + u32::from(new_count > 0),
                new_count,
                lines: lines[start..end].to_vec(),
            };
            old_before += old_count;
            new_before += new_count;
            shown = end;
            hunk
        })
        .collect()
}

fn count(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `diff` as `git diff` prints it, without the `@@` header.
    fn printed(hunks: &[TextDiffHunk]) -> Vec<String> {
        hunks
            .iter()
            .flat_map(|hunk| &hunk.lines)
            .map(|line| {
                let sign = match line.kind {
                    TextDiffLineKind::Context => ' ',
                    TextDiffLineKind::Removed => '-',
                    TextDiffLineKind::Added => '+',
                };
                format!("{sign}{}", line.text)
            })
            .collect()
    }

    /// Both texts rebuilt from the script.
    fn apply<'a>(edits: &[Edit], old: &[&'a str], new: &[&'a str]) -> (Vec<&'a str>, Vec<&'a str>) {
        let (mut a, mut b) = (Vec::new(), Vec::new());
        for edit in edits {
            match *edit {
                Edit::Equal(x, y) => {
                    assert_eq!(old[x], new[y]);
                    a.push(old[x]);
                    b.push(new[y]);
                }
                Edit::Delete(x) => a.push(old[x]),
                Edit::Insert(y) => b.push(new[y]),
            }
        }
        (a, b)
    }

    fn changes(edits: &[Edit]) -> usize {
        edits
            .iter()
            .filter(|edit| !matches!(edit, Edit::Equal(..)))
            .count()
    }

    #[test]
    fn line_endings_and_the_final_break_make_no_line() {
        assert_eq!(lines("a\r\nb\n"), ["a", "b"]);
        assert_eq!(lines("a\n\n"), ["a", ""]);
        assert_eq!(lines("\n"), [""]);
        assert!(lines("").is_empty());
    }

    #[test]
    fn the_classic_example_has_five_edits() {
        let old: Vec<&str> = "A B C A B B A".split(' ').collect();
        let new: Vec<&str> = "C B A B A C".split(' ').collect();
        let edits = edit_script(&old, &new, MAX_EDIT_DISTANCE);
        assert_eq!(changes(&edits), 5);
        assert_eq!(apply(&edits, &old, &new), (old.clone(), new.clone()));
    }

    #[test]
    fn every_script_rebuilds_both_texts_and_is_the_shortest() {
        // Every pair of texts of up to five lines over two letters, against
        // the longest common subsequence.
        let texts: Vec<Vec<&str>> = (0..=5_u32)
            .flat_map(|len| (0..1_u32 << len).map(move |bits| (len, bits)))
            .map(|(len, bits)| {
                (0..len)
                    .map(|i| if bits >> i & 1 == 1 { "x" } else { "y" })
                    .collect()
            })
            .collect();
        for old in &texts {
            for new in &texts {
                let edits = edit_script(old, new, MAX_EDIT_DISTANCE);
                assert_eq!(&apply(&edits, old, new), &(old.clone(), new.clone()));
                let mut common = vec![vec![0; new.len() + 1]; old.len() + 1];
                for (i, a) in old.iter().enumerate() {
                    for (j, b) in new.iter().enumerate() {
                        common[i + 1][j + 1] = if a == b {
                            common[i][j] + 1
                        } else {
                            common[i][j + 1].max(common[i + 1][j])
                        };
                    }
                }
                let shortest = old.len() + new.len() - 2 * common[old.len()][new.len()];
                assert_eq!(changes(&edits), shortest, "{old:?} -> {new:?}");
            }
        }
    }

    #[test]
    fn past_the_limit_the_middle_is_replaced_whole() {
        let old = ["same", "a", "b", "c", "end"];
        let new = ["same", "x", "b", "z", "end"];
        let edits = edit_script(&old, &new, 3);
        assert_eq!(changes(&edits), 6);
        assert_eq!(apply(&edits, &old, &new), (old.to_vec(), new.to_vec()));
        assert_eq!(changes(&edit_script(&old, &new, 4)), 4);
    }

    #[test]
    fn hunks_have_context_and_gits_line_numbers() {
        let old: Vec<String> = (1..=20).map(|i| i.to_string()).collect();
        let mut new = old.clone();
        new[4] = "five".into();
        new.remove(14);
        let old: Vec<&str> = old.iter().map(String::as_str).collect();
        let new: Vec<&str> = new.iter().map(String::as_str).collect();
        let hunks = diff(&old, &new);
        let headers: Vec<(u32, u32, u32, u32)> = hunks
            .iter()
            .map(|h| (h.old_start, h.old_count, h.new_start, h.new_count))
            .collect();
        assert_eq!(headers, [(2, 7, 2, 7), (12, 7, 12, 6)]);
        assert_eq!(
            printed(&hunks[..1]),
            [" 2", " 3", " 4", "-5", "+five", " 6", " 7", " 8"]
        );
        let removed = &hunks[1].lines[3];
        assert_eq!((removed.old_number, removed.new_number), (Some(15), None));
        assert_eq!(hunks[1].lines[4].old_number, Some(16));
        assert_eq!(hunks[1].lines[4].new_number, Some(15));
    }

    #[test]
    fn hunks_whose_contexts_touch_are_one() {
        let old: Vec<String> = (0..12).map(|i| i.to_string()).collect();
        let change = |at: &[usize]| {
            let mut new = old.clone();
            for i in at {
                new[*i] = "changed".into();
            }
            let new: Vec<&str> = new.iter().map(String::as_str).collect();
            let old: Vec<&str> = old.iter().map(String::as_str).collect();
            diff(&old, &new).len()
        };
        assert_eq!(change(&[1, 8]), 1);
        assert_eq!(change(&[1, 9]), 2);
    }

    #[test]
    fn a_side_without_lines_starts_at_zero() {
        let added = diff(&[], &["a", "b"]);
        assert_eq!(
            (
                added[0].old_start,
                added[0].old_count,
                added[0].new_start,
                added[0].new_count
            ),
            (0, 0, 1, 2)
        );
        let removed = diff(&["a"], &[]);
        assert_eq!((removed[0].old_start, removed[0].new_start), (1, 0));
        assert!(diff(&["a"], &["a"]).is_empty());
        assert!(diff(&[], &[]).is_empty());
    }
}
