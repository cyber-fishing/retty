//! Pure unified diff generation and top-level Markdown block splitting for Retty Canvas.

const MAX_LCS_SPAN: usize = 1500;
const CONTEXT_LINES: usize = 3;

/// Generates a standard unified diff between `original` and `edited`.
/// Returns `None` when the two strings are identical.
pub fn unified_diff(title: &str, original: &str, edited: &str) -> Option<String> {
    if original == edited {
        return None;
    }
    let old: Vec<&str> = original.lines().collect();
    let new: Vec<&str> = edited.lines().collect();
    let mut ops = diff_ops(&old, &new);
    if ops.is_empty() {
        // Only trailing-newline differences remain; emit a single metadata hunk.
        return Some(format!(
            "--- a/{title}\n+++ b/{title}\n@@ -{},0 +{},0 @@\n\\ Trailing newline changed\n",
            old.len(),
            new.len()
        ));
    }
    // Check if there are any non-equal ops at all.
    if !ops.iter().any(|op| !matches!(op, DiffOp::Equal(_, _))) {
        return Some(format!(
            "--- a/{title}\n+++ b/{title}\n@@ -{},0 +{},0 @@\n\\ Trailing newline changed\n",
            old.len(),
            new.len()
        ));
    }

    let mut out = format!("--- a/{title}\n+++ b/{title}\n");
    let mut i = 0;
    while i < ops.len() {
        if matches!(ops[i], DiffOp::Equal(_, _)) {
            i += 1;
            continue;
        }
        let hunk_start = i.saturating_sub(CONTEXT_LINES);
        let mut hunk_end = i;
        while hunk_end < ops.len() {
            if !matches!(ops[hunk_end], DiffOp::Equal(_, _)) {
                hunk_end += 1;
                continue;
            }
            // Merge adjacent changes separated by at most 2 * CONTEXT_LINES equal lines.
            let eq_start = hunk_end;
            while hunk_end < ops.len() && matches!(ops[hunk_end], DiffOp::Equal(_, _)) {
                hunk_end += 1;
            }
            if hunk_end < ops.len() && (hunk_end - eq_start) <= CONTEXT_LINES * 2 {
                continue;
            }
            hunk_end = (eq_start + CONTEXT_LINES).min(ops.len());
            break;
        }

        let (mut old_start, mut new_start) = (old.len(), new.len());
        let (mut old_count, mut new_count) = (0usize, 0usize);
        let mut found_old = false;
        let mut found_new = false;
        for op in &ops[hunk_start..hunk_end] {
            match *op {
                DiffOp::Equal(o, n) => {
                    if !found_old {
                        old_start = o;
                        found_old = true;
                    }
                    if !found_new {
                        new_start = n;
                        found_new = true;
                    }
                    old_count += 1;
                    new_count += 1;
                }
                DiffOp::Delete(o) => {
                    if !found_old {
                        old_start = o;
                        found_old = true;
                    }
                    old_count += 1;
                }
                DiffOp::Insert(n) => {
                    if !found_new {
                        new_start = n;
                        found_new = true;
                    }
                    new_count += 1;
                }
            }
        }
        if !found_old {
            old_start = old_pos_before(&ops, hunk_start);
        }
        if !found_new {
            new_start = new_pos_before(&ops, hunk_start);
        }
        let header_old = if old_count == 0 {
            old_start
        } else {
            old_start + 1
        };
        let header_new = if new_count == 0 {
            new_start
        } else {
            new_start + 1
        };
        out.push_str(&format!(
            "@@ -{header_old},{old_count} +{header_new},{new_count} @@\n"
        ));
        for op in &ops[hunk_start..hunk_end] {
            match *op {
                DiffOp::Equal(o, _) => {
                    out.push(' ');
                    out.push_str(old[o]);
                    out.push('\n');
                }
                DiffOp::Delete(o) => {
                    out.push('-');
                    out.push_str(old[o]);
                    out.push('\n');
                }
                DiffOp::Insert(n) => {
                    out.push('+');
                    out.push_str(new[n]);
                    out.push('\n');
                }
            }
        }
        i = hunk_end;
    }
    ops.clear();
    Some(out)
}

#[derive(Clone, Copy)]
enum DiffOp {
    Equal(usize, usize),
    Delete(usize),
    Insert(usize),
}

fn old_pos_before(ops: &[DiffOp], idx: usize) -> usize {
    for op in ops[..idx].iter().rev() {
        match *op {
            DiffOp::Equal(o, _) | DiffOp::Delete(o) => return o + 1,
            DiffOp::Insert(_) => {}
        }
    }
    0
}

fn new_pos_before(ops: &[DiffOp], idx: usize) -> usize {
    for op in ops[..idx].iter().rev() {
        match *op {
            DiffOp::Equal(_, n) | DiffOp::Insert(n) => return n + 1,
            DiffOp::Delete(_) => {}
        }
    }
    0
}

fn diff_ops(old: &[&str], new: &[&str]) -> Vec<DiffOp> {
    let mut prefix = 0;
    while prefix < old.len() && prefix < new.len() && old[prefix] == new[prefix] {
        prefix += 1;
    }
    let mut old_end = old.len();
    let mut new_end = new.len();
    while old_end > prefix && new_end > prefix && old[old_end - 1] == new[new_end - 1] {
        old_end -= 1;
        new_end -= 1;
    }

    let mut ops = Vec::with_capacity(old.len().max(new.len()));
    for idx in 0..prefix {
        ops.push(DiffOp::Equal(idx, idx));
    }

    let m = old_end - prefix;
    let n = new_end - prefix;
    if m == 0 {
        for j in 0..n {
            ops.push(DiffOp::Insert(prefix + j));
        }
    } else if n == 0 {
        for i in 0..m {
            ops.push(DiffOp::Delete(prefix + i));
        }
    } else if m > MAX_LCS_SPAN || n > MAX_LCS_SPAN {
        for i in 0..m {
            ops.push(DiffOp::Delete(prefix + i));
        }
        for j in 0..n {
            ops.push(DiffOp::Insert(prefix + j));
        }
    } else {
        // Standard suffix LCS DP table over the differing middle slice only.
        let cols = n + 1;
        let mut dp = vec![0u32; (m + 1) * cols];
        for i in (0..m).rev() {
            for j in (0..n).rev() {
                dp[i * cols + j] = if old[prefix + i] == new[prefix + j] {
                    dp[(i + 1) * cols + j + 1] + 1
                } else {
                    dp[(i + 1) * cols + j].max(dp[i * cols + j + 1])
                };
            }
        }
        let (mut i, mut j) = (0usize, 0usize);
        while i < m && j < n {
            if old[prefix + i] == new[prefix + j] {
                ops.push(DiffOp::Equal(prefix + i, prefix + j));
                i += 1;
                j += 1;
            } else if dp[(i + 1) * cols + j] >= dp[i * cols + j + 1] {
                ops.push(DiffOp::Delete(prefix + i));
                i += 1;
            } else {
                ops.push(DiffOp::Insert(prefix + j));
                j += 1;
            }
        }
        while i < m {
            ops.push(DiffOp::Delete(prefix + i));
            i += 1;
        }
        while j < n {
            ops.push(DiffOp::Insert(prefix + j));
            j += 1;
        }
    }

    let suffix_len = old.len() - old_end;
    for k in 0..suffix_len {
        ops.push(DiffOp::Equal(old_end + k, new_end + k));
    }
    ops
}

/// Splits Markdown into top-level logical blocks for Read-mode hover-to-quote while
/// keeping fenced code blocks, display math blocks, and pipe tables intact.
pub fn split_markdown_blocks(src: &str) -> Vec<String> {
    let mut blocks = Vec::new();
    let mut current: Vec<&str> = Vec::new();
    let mut fence: Option<(char, usize)> = None;
    let mut in_math = false;
    let mut in_table = false;

    let flush = |blocks: &mut Vec<String>, current: &mut Vec<&str>| {
        if !current.is_empty() {
            let text = current.join("\n");
            let trimmed = text.trim_end();
            if !trimmed.is_empty() {
                blocks.push(trimmed.to_owned());
            }
            current.clear();
        }
    };

    for line in src.lines() {
        let trimmed = line.trim_start();
        if let Some((ch, min_len)) = fence {
            current.push(line);
            if is_closing_fence(trimmed, ch, min_len) {
                fence = None;
                flush(&mut blocks, &mut current);
            }
            continue;
        }
        if in_math {
            current.push(line);
            if trimmed.trim_end() == "$$" {
                in_math = false;
                flush(&mut blocks, &mut current);
            }
            continue;
        }
        if let Some(open) = opening_fence(trimmed) {
            flush(&mut blocks, &mut current);
            in_table = false;
            fence = Some(open);
            current.push(line);
            continue;
        }
        if trimmed.trim_end() == "$$" {
            flush(&mut blocks, &mut current);
            in_table = false;
            in_math = true;
            current.push(line);
            continue;
        }
        if trimmed.trim_end().is_empty() {
            in_table = false;
            flush(&mut blocks, &mut current);
            continue;
        }
        let table_line = is_table_line(trimmed);
        if table_line {
            if !in_table {
                flush(&mut blocks, &mut current);
                in_table = true;
            }
            current.push(line);
            continue;
        }
        if in_table {
            in_table = false;
            flush(&mut blocks, &mut current);
        }
        current.push(line);
    }
    flush(&mut blocks, &mut current);
    blocks
}

fn opening_fence(trimmed: &str) -> Option<(char, usize)> {
    let mut chars = trimmed.chars();
    let ch = chars.next()?;
    if ch != '`' && ch != '~' {
        return None;
    }
    let count = 1 + chars.take_while(|&c| c == ch).count();
    (count >= 3).then_some((ch, count))
}

fn is_closing_fence(trimmed: &str, ch: char, min_len: usize) -> bool {
    let count = trimmed.chars().take_while(|&c| c == ch).count();
    count >= min_len && trimmed[count..].trim().is_empty()
}

fn is_table_line(trimmed: &str) -> bool {
    trimmed.starts_with('|')
        || (trimmed.contains('|')
            && trimmed
                .chars()
                .all(|c| matches!(c, '|' | '-' | ':' | ' ' | '\t')))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unified_diff_returns_none_when_identical() {
        assert_eq!(unified_diff("note.md", "a\nb\n", "a\nb\n"), None);
    }

    #[test]
    fn unified_diff_handles_single_line_and_multi_hunk_edits() {
        let orig = "l1\nl2\nl3\nl4\nl5\nl6\nl7\nl8\nl9\nl10\nl11\nl12\n";
        let edit = "l1\nL2\nl3\nl4\nl5\nl6\nl7\nl8\nl9\nl10\nl11\nL12\n";
        let diff = unified_diff("doc.md", orig, edit).unwrap();
        assert!(diff.contains("--- a/doc.md\n+++ b/doc.md\n"));
        assert!(diff.contains("-l2\n+L2\n"));
        assert!(diff.contains("-l12\n+L12\n"));
        assert_eq!(diff.matches("@@ ").count(), 2);
    }

    #[test]
    fn unified_diff_handles_bof_and_eof_insert_delete() {
        let diff = unified_diff("a.md", "b\nc\n", "a\nb\n").unwrap();
        assert!(diff.contains("+a\n"));
        assert!(diff.contains("-c\n"));
    }

    #[test]
    fn split_markdown_blocks_preserves_code_math_and_tables() {
        let src = "\
# Heading

Paragraph one
continued line.

```rust
fn main() {
    println!(\"hi\");
}
```

$$
E = mc^2
$$

| A | B |
| --- | --- |
| 1 | 2 |

Final line.
";
        let blocks = split_markdown_blocks(src);
        assert_eq!(blocks.len(), 6);
        assert_eq!(blocks[0], "# Heading");
        assert_eq!(blocks[1], "Paragraph one\ncontinued line.");
        assert!(blocks[2].starts_with("```rust\n") && blocks[2].ends_with("```"));
        assert!(blocks[3].starts_with("$$\n") && blocks[3].ends_with("$$"));
        assert!(blocks[4].starts_with("| A | B |") && blocks[4].ends_with("| 1 | 2 |"));
        assert_eq!(blocks[5], "Final line.");
    }
}
