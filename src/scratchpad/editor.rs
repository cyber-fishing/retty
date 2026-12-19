//! Cursor- and selection-aware Markdown editing operations for the Scratchpad Composer.
//!
//! Every operation mutates `TextEdit` in place via recorded edits (`insert_user` /
//! `replace_text_recorded`) instead of replacing the `TextEdit` instance, preserving
//! full Undo/Redo history and placing the caret where the user expects.

use rune::TextEdit;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MarkdownAction {
    Bold,
    Italic,
    InlineCode,
    CodeBlock,
    Heading,
    Quote,
    BulletList,
    TaskList,
    MathBlock,
    Link,
}

/// Inserts `snippet` at the current caret/selection with full Undo support.
/// When `ensure_newline` is true, prefixes `\n` if the byte immediately before the
/// selection start is neither beginning-of-text nor `\n`.
pub fn insert_text_at_cursor(edit: &mut TextEdit, snippet: &str, ensure_newline: bool) {
    let (start, end) = edit.range();
    let need_nl = ensure_newline && start > 0 && !edit.text[..start].ends_with('\n');
    let mut payload = String::with_capacity(snippet.len() + usize::from(need_nl));
    if need_nl {
        payload.push('\n');
    }
    payload.push_str(snippet);
    edit.set_selection(start, end);
    edit.insert_user(&payload);
}

/// Applies a Markdown formatting action at the current cursor or selection.
pub fn apply_markdown_action(edit: &mut TextEdit, action: MarkdownAction) {
    match action {
        MarkdownAction::Bold => toggle_inline_wrap(edit, "**", "**"),
        MarkdownAction::Italic => toggle_inline_wrap(edit, "*", "*"),
        MarkdownAction::InlineCode => {
            if edit.selected().contains('\n') {
                wrap_fenced_block(edit, "```", "```");
            } else {
                toggle_inline_wrap(edit, "`", "`");
            }
        }
        MarkdownAction::CodeBlock => wrap_fenced_block(edit, "```", "```"),
        MarkdownAction::MathBlock => wrap_fenced_block(edit, "$$", "$$"),
        MarkdownAction::Heading => toggle_line_prefix(edit, "## "),
        MarkdownAction::Quote => toggle_line_prefix(edit, "> "),
        MarkdownAction::BulletList => toggle_line_prefix(edit, "- "),
        MarkdownAction::TaskList => toggle_line_prefix(edit, "- [ ] "),
        MarkdownAction::Link => insert_link(edit),
    }
}

fn toggle_inline_wrap(edit: &mut TextEdit, left: &str, right: &str) {
    let (start, end) = edit.range();
    if start == end {
        // Check if caret sits right between empty markers `**|**` -> collapse them.
        if start >= left.len()
            && end + right.len() <= edit.text.len()
            && edit.text[start - left.len()..start] == *left
            && edit.text[end..end + right.len()] == *right
        {
            edit.set_selection(start - left.len(), end + right.len());
            edit.insert_user("");
            return;
        }
        let combined = format!("{left}{right}");
        edit.insert_user(&combined);
        edit.set_caret(start + left.len());
        return;
    }

    // If selection is immediately surrounded by markers outside, unwrap them.
    if start >= left.len()
        && end + right.len() <= edit.text.len()
        && edit.text[start - left.len()..start] == *left
        && edit.text[end..end + right.len()] == *right
    {
        let inner = edit.text[start..end].to_owned();
        let new_start = start - left.len();
        edit.set_selection(new_start, end + right.len());
        edit.insert_user(&inner);
        edit.set_selection(new_start, new_start + inner.len());
        return;
    }

    let selected = edit.text[start..end].to_owned();
    // If selection itself starts & ends with markers, unwrap inside.
    if selected.len() >= left.len() + right.len()
        && selected.starts_with(left)
        && selected.ends_with(right)
    {
        let inner = selected[left.len()..selected.len() - right.len()].to_owned();
        edit.set_selection(start, end);
        edit.insert_user(&inner);
        edit.set_selection(start, start + inner.len());
        return;
    }

    let wrapped = format!("{left}{selected}{right}");
    edit.set_selection(start, end);
    edit.insert_user(&wrapped);
    edit.set_selection(start + left.len(), start + left.len() + selected.len());
}

fn wrap_fenced_block(edit: &mut TextEdit, open: &str, close: &str) {
    let (start, end) = edit.range();
    let selected = edit.text[start..end].to_owned();
    let lead = if start > 0 && !edit.text[..start].ends_with('\n') {
        "\n"
    } else {
        ""
    };
    let trail = if end < edit.text.len() && !edit.text[end..].starts_with('\n') {
        "\n"
    } else {
        ""
    };
    let block = format!("{lead}{open}\n{selected}\n{close}{trail}");
    let inner_start = start + lead.len() + open.len() + 1;
    let inner_end = inner_start + selected.len();
    edit.set_selection(start, end);
    edit.insert_user(&block);
    if selected.is_empty() {
        edit.set_caret(inner_start);
    } else {
        edit.set_selection(inner_start, inner_end);
    }
}

fn insert_link(edit: &mut TextEdit) {
    let (start, end) = edit.range();
    let selected = edit.text[start..end].to_owned();
    if selected.is_empty() {
        edit.insert_user("[](url)");
        edit.set_caret(start + 1);
    } else if selected.starts_with("http://") || selected.starts_with("https://") {
        let out = format!("[]({selected})");
        edit.set_selection(start, end);
        edit.insert_user(&out);
        edit.set_caret(start + 1);
    } else {
        let out = format!("[{selected}](url)");
        let url_start = start + 1 + selected.len() + 2;
        edit.set_selection(start, end);
        edit.insert_user(&out);
        edit.set_selection(url_start, url_start + 3);
    }
}

fn expanded_line_bounds(text: &str, start: usize, end: usize) -> (usize, usize) {
    let line_start = text[..start].rfind('\n').map_or(0, |i| i + 1);
    let line_end = text[end..].find('\n').map_or(text.len(), |rel| end + rel);
    (line_start, line_end)
}

fn toggle_line_prefix(edit: &mut TextEdit, prefix: &str) {
    let (start, end) = edit.range();
    let (line_start, line_end) = expanded_line_bounds(&edit.text, start, end);
    let slice = &edit.text[line_start..line_end];
    let lines: Vec<&str> = slice.split('\n').collect();
    let all_have_prefix = !lines.is_empty()
        && lines
            .iter()
            .all(|line| line.is_empty() || line.starts_with(prefix));

    let mut out = String::with_capacity(slice.len() + lines.len() * prefix.len());
    for (idx, line) in lines.iter().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        if all_have_prefix {
            out.push_str(line.strip_prefix(prefix).unwrap_or(line));
        } else {
            out.push_str(prefix);
            out.push_str(line);
        }
    }
    let single_line = lines.len() == 1;
    let delta_single = if all_have_prefix {
        -(prefix.len() as isize)
    } else {
        prefix.len() as isize
    };

    edit.set_selection(line_start, line_end);
    edit.insert_user(&out);
    if single_line && start == end {
        let next = (start as isize + delta_single)
            .clamp(line_start as isize, (line_start + out.len()) as isize)
            as usize;
        edit.set_caret(next);
    } else {
        edit.set_selection(line_start, line_start + out.len());
    }
}

/// Handles `Tab` (indent) and `Shift+Tab` (unindent) by 2 spaces across the active
/// line or selection while preserving Undo history.
pub fn indent_lines(edit: &mut TextEdit, unindent: bool) -> bool {
    const INDENT: &str = "  ";
    let (start, end) = edit.range();
    if !unindent && start == end && !edit.text[..start].ends_with('\n') && start > 0 {
        // Inside a line with no selection: insert 2 spaces right at caret.
        edit.insert_user(INDENT);
        return true;
    }

    let (line_start, line_end) = expanded_line_bounds(&edit.text, start, end);
    let slice = &edit.text[line_start..line_end];
    let lines: Vec<&str> = slice.split('\n').collect();
    let mut out = String::with_capacity(slice.len() + lines.len() * 2);
    let mut changed = false;
    let mut first_line_delta: isize = 0;

    for (idx, line) in lines.iter().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        if unindent {
            if let Some(rest) = line.strip_prefix(INDENT) {
                out.push_str(rest);
                changed = true;
                if idx == 0 {
                    first_line_delta = -2;
                }
            } else if let Some(rest) = line.strip_prefix('\t') {
                out.push_str(rest);
                changed = true;
                if idx == 0 {
                    first_line_delta = -1;
                }
            } else if let Some(rest) = line.strip_prefix(' ') {
                out.push_str(rest);
                changed = true;
                if idx == 0 {
                    first_line_delta = -1;
                }
            } else {
                out.push_str(line);
            }
        } else {
            out.push_str(INDENT);
            out.push_str(line);
            changed = true;
            if idx == 0 {
                first_line_delta = 2;
            }
        }
    }

    if !changed {
        return true;
    }
    edit.set_selection(line_start, line_end);
    edit.insert_user(&out);
    if start == end {
        let next = (start as isize + first_line_delta)
            .clamp(line_start as isize, (line_start + out.len()) as isize)
            as usize;
        edit.set_caret(next);
    } else {
        edit.set_selection(line_start, line_start + out.len());
    }
    true
}

/// Smart `Enter` handler for Markdown lists and blockquotes:
/// - Continues `- `, `* `, `- [ ] `, `- [x] `, `1. `, `> ` onto the next line.
/// - Exits cleanly when pressing Enter on an empty list marker (removing the empty prefix).
///
/// Returns `true` when the Enter key was handled.
pub fn continue_list_on_enter(edit: &mut TextEdit) -> bool {
    let (start, end) = edit.range();
    if start != end {
        return false;
    }
    let line_start = edit.text[..start].rfind('\n').map_or(0, |i| i + 1);
    let before = &edit.text[line_start..start];
    let rest_of_line = edit.text[start..].split('\n').next().unwrap_or("");

    let indent_len = before
        .bytes()
        .take_while(|&b| b == b' ' || b == b'\t')
        .count();
    let indent = &before[..indent_len];
    let after_indent = &before[indent_len..];

    let parsed: Option<(usize, String)> = if let Some(tail) = after_indent
        .strip_prefix("- [ ] ")
        .or_else(|| after_indent.strip_prefix("- [x] "))
        .or_else(|| after_indent.strip_prefix("- [X] "))
    {
        if tail.trim().is_empty() && rest_of_line.trim().is_empty() {
            Some((indent_len + 6, String::new()))
        } else {
            Some((indent_len + 6, format!("{indent}- [ ] ")))
        }
    } else if let Some(tail) = after_indent.strip_prefix("- ") {
        if tail.trim().is_empty() && rest_of_line.trim().is_empty() {
            Some((indent_len + 2, String::new()))
        } else {
            Some((indent_len + 2, format!("{indent}- ")))
        }
    } else if let Some(tail) = after_indent.strip_prefix("* ") {
        if tail.trim().is_empty() && rest_of_line.trim().is_empty() {
            Some((indent_len + 2, String::new()))
        } else {
            Some((indent_len + 2, format!("{indent}* ")))
        }
    } else if let Some(tail) = after_indent.strip_prefix("> ") {
        if tail.trim().is_empty() && rest_of_line.trim().is_empty() {
            Some((indent_len + 2, String::new()))
        } else {
            Some((indent_len + 2, format!("{indent}> ")))
        }
    } else {
        let digits = after_indent
            .bytes()
            .take_while(|b| b.is_ascii_digit())
            .count();
        if digits > 0
            && after_indent.len() >= digits + 2
            && &after_indent[digits..digits + 2] == ". "
            && let Ok(num) = after_indent[..digits].parse::<u64>()
        {
            let tail = &after_indent[digits + 2..];
            if tail.trim().is_empty() && rest_of_line.trim().is_empty() {
                Some((indent_len + digits + 2, String::new()))
            } else {
                Some((indent_len + digits + 2, format!("{indent}{}. ", num + 1)))
            }
        } else {
            None
        }
    };

    let Some((prefix_len, next_prefix)) = parsed else {
        return false;
    };

    if next_prefix.is_empty() {
        // Clear the empty list marker to exit the list smoothly.
        edit.set_selection(line_start, line_start + prefix_len);
        edit.insert_user("");
    } else {
        let insertion = format!("\n{next_prefix}");
        edit.insert_user(&insertion);
    }
    true
}

/// Clears the composer text while keeping it recoverable via Undo (`Cmd+Z`/`Ctrl+Z`).
pub fn clear_draft_recorded(edit: &mut TextEdit) {
    if !edit.text.is_empty() {
        edit.replace_text_recorded("");
    }
}

pub(crate) const DEFAULT_COMPOSER_HEIGHT: f32 = 168.0;
pub(crate) const MIN_COMPOSER_HEIGHT: f32 = 104.0;
pub(crate) const MAX_COMPOSER_HEIGHT: f32 = 460.0;

impl super::Scratchpad {
    pub fn apply_markdown_action(&mut self, session_id: usize, action: MarkdownAction) {
        let pad = self.pad_mut(session_id);
        pad.ensure_composer_visible();
        pad.composer.mode = super::Mode::Edit;
        apply_markdown_action(&mut pad.composer.edit, action);
    }

    pub fn indent_composer(&mut self, session_id: usize, unindent: bool) -> bool {
        let pad = self.pad_mut(session_id);
        if pad.composer.mode != super::Mode::Edit {
            return false;
        }
        indent_lines(&mut pad.composer.edit, unindent)
    }

    pub fn continue_composer_list(&mut self, session_id: usize) -> bool {
        let pad = self.pad_mut(session_id);
        if pad.composer.mode != super::Mode::Edit {
            return false;
        }
        continue_list_on_enter(&mut pad.composer.edit)
    }

    pub fn clear_composer_draft(&mut self, session_id: usize) {
        let pad = self.pad_mut(session_id);
        clear_draft_recorded(&mut pad.composer.edit);
        for att in pad.composer.attachments.drain(..) {
            #[cfg(unix)]
            att.cancel.cancel();
            let _ = att;
        }
        pad.composer.deliver_as_file = false;
    }

    pub fn toggle_composer_expanded(&mut self, session_id: usize) {
        let pad = self.pad_mut(session_id);
        pad.composer_expanded = !pad.composer_expanded;
    }

    pub fn resize_composer_height(&mut self, session_id: usize, drag: &rune::Drag) {
        match drag.phase {
            rune::Phase::Down => {
                let current = self.pad(session_id).composer_height;
                self.composer_drag_start = Some((session_id, current));
            }
            rune::Phase::Move => {
                if let Some((owner, start)) = self.composer_drag_start
                    && owner == session_id
                {
                    let pad = self.pad_mut(session_id);
                    pad.composer_expanded = false;
                    // Dragging divider UP (negative dy) grows the bottom Composer taller.
                    pad.composer_height =
                        (start - drag.dy).clamp(MIN_COMPOSER_HEIGHT, MAX_COMPOSER_HEIGHT);
                }
            }
            rune::Phase::Up => {
                if let Some((owner, start)) = self.composer_drag_start.take()
                    && owner == session_id
                {
                    let pad = self.pad_mut(session_id);
                    if drag.cancelled() {
                        pad.composer_height = start;
                    } else if drag.clicks >= 2 && drag.dy.abs() < 4.0 {
                        pad.composer_height = DEFAULT_COMPOSER_HEIGHT;
                        pad.composer_expanded = false;
                    }
                }
            }
        }
    }

    /// Saves pasted PNG bytes into Retty's managed cache (falling back to a private temp
    /// directory when `$HOME/.retty` is unavailable) so both local and remote Scratchpad
    /// sessions can render a live thumbnail immediately and stage/upload the file cleanly.
    pub(crate) fn save_clipboard_png(png_bytes: &[u8]) -> Result<std::path::PathBuf, String> {
        let name = format!("screenshot-{}.png", super::now_millis_monotonic());
        #[cfg(unix)]
        if let Ok(path) = retty_daemon::cache::put(&name, png_bytes) {
            return Ok(path);
        }
        let dir = std::env::temp_dir().join("retty-clipboard");
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
        }
        let path = dir.join(name);
        std::fs::write(&path, png_bytes).map_err(|e| e.to_string())?;
        Ok(path)
    }

    pub fn open_mermaid_zoom(&mut self, title: &str, source: &str, svg_doc: Option<String>) {
        self.lightbox.reset();
        if let Some(svg_str) = svg_doc
            && let Ok((w, h, rgba)) = super::svg::rasterize_svg(svg_str.as_bytes())
        {
            let img = self.image_cache.rgba(w, h, rgba);
            self.zoom_target = Some(super::ZoomTarget {
                src: "mermaid".into(),
                alt: title.to_owned(),
                content: super::ZoomContent::Image(img),
            });
            return;
        }
        self.zoom_target = Some(super::ZoomTarget {
            src: "mermaid".into(),
            alt: title.to_owned(),
            content: super::ZoomContent::Mermaid {
                source: source.to_owned(),
            },
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inline_wrap_toggles_selection_and_places_caret_inside_when_empty() {
        let mut edit = TextEdit::new("hello world");
        edit.set_selection(6, 11);
        apply_markdown_action(&mut edit, MarkdownAction::Bold);
        assert_eq!(edit.text, "hello **world**");
        assert_eq!(edit.selected(), "world");

        // Applying Bold again unwraps cleanly.
        apply_markdown_action(&mut edit, MarkdownAction::Bold);
        assert_eq!(edit.text, "hello world");
        assert_eq!(edit.selected(), "world");

        // Empty selection inserts markers and centers caret.
        let mut empty = TextEdit::new("");
        apply_markdown_action(&mut empty, MarkdownAction::Bold);
        assert_eq!(empty.text, "****");
        assert_eq!(empty.range(), (2, 2));
        apply_markdown_action(&mut empty, MarkdownAction::Bold);
        assert_eq!(empty.text, "");
    }

    #[test]
    fn line_prefixes_and_code_blocks_act_on_current_line_and_selection() {
        let mut edit = TextEdit::new("first\nsecond\nthird");
        edit.set_caret(8); // inside "second"
        apply_markdown_action(&mut edit, MarkdownAction::Heading);
        assert_eq!(edit.text, "first\n## second\nthird");
        apply_markdown_action(&mut edit, MarkdownAction::Heading);
        assert_eq!(edit.text, "first\nsecond\nthird");

        // Multiline selection toggles task list across selected lines.
        edit.set_selection(0, 12);
        apply_markdown_action(&mut edit, MarkdownAction::TaskList);
        assert_eq!(edit.text, "- [ ] first\n- [ ] second\nthird");

        // Code block wraps selection cleanly.
        let mut code = TextEdit::new("let x = 1;");
        code.set_selection(0, 10);
        apply_markdown_action(&mut code, MarkdownAction::CodeBlock);
        assert_eq!(code.text, "```\nlet x = 1;\n```");
    }

    #[test]
    fn tab_indentation_and_smart_list_continuation_work() {
        let mut edit = TextEdit::new("a\nb");
        edit.set_selection(0, 3);
        assert!(indent_lines(&mut edit, false));
        assert_eq!(edit.text, "  a\n  b");
        assert!(indent_lines(&mut edit, true));
        assert_eq!(edit.text, "a\nb");

        // Numbered list increments on Enter and exits on empty item.
        let mut list = TextEdit::new("1. first");
        list.set_caret(list.text.len());
        assert!(continue_list_on_enter(&mut list));
        assert_eq!(list.text, "1. first\n2. ");
        // Pressing Enter again on empty "2. " exits list cleanly.
        assert!(continue_list_on_enter(&mut list));
        assert_eq!(list.text, "1. first\n");

        // Checkbox item continues unchecked.
        let mut task = TextEdit::new("- [x] done");
        task.set_caret(task.text.len());
        assert!(continue_list_on_enter(&mut task));
        assert_eq!(task.text, "- [x] done\n- [ ] ");

        // Ordinary prose line returns false for default Enter.
        let mut prose = TextEdit::new("plain sentence");
        prose.set_caret(prose.text.len());
        assert!(!continue_list_on_enter(&mut prose));
    }

    #[test]
    fn insert_text_at_cursor_respects_caret_and_cjk_boundaries() {
        let mut edit = TextEdit::new("你好世界");
        let mid = "你好".len();
        edit.set_caret(mid);
        insert_text_at_cursor(&mut edit, "![图](<a.png>)", false);
        assert_eq!(edit.text, "你好![图](<a.png>)世界");
    }
}
