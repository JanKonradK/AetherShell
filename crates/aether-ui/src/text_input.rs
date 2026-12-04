//! Single-line Unicode text editor model (caret, selection, clipboard text, undo/redo) shared by
//! every AetherShell surface and app role. Pure data: no window or rendering code.
//!
//! Moved from `aether-shell/src/input.rs` (v6.0); the shell keeps a `pub use` shim.

use std::collections::VecDeque;

/// Longest text accepted, in `char`s.
pub const MAX_CHARS: usize = 400;
const MAX_UNDO: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Snapshot {
    text: String,
    cursor: usize,
    anchor: Option<usize>,
}

#[derive(Debug, Default, Clone)]
pub struct TextInput {
    text: String,
    /// Caret position in Unicode scalar (`char`) indices (`0..=char_len`).
    cursor: usize,
    /// Selection anchor in `char` indices when a range is selected.
    anchor: Option<usize>,
    high: Option<u16>,
    undo_stack: VecDeque<Snapshot>,
    redo_stack: Vec<Snapshot>,
}

impl TextInput {
    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn selection(&self) -> Option<(usize, usize)> {
        let a = self.anchor?;
        (a != self.cursor).then(|| (a.min(self.cursor), a.max(self.cursor)))
    }

    pub fn selected_text(&self) -> Option<&str> {
        let (start, end) = self.selection()?;
        let b0 = char_to_byte(&self.text, start);
        let b1 = char_to_byte(&self.text, end);
        self.text.get(b0..b1)
    }

    /// Text before the caret.
    pub fn prefix_before_cursor(&self) -> &str {
        let end = char_to_byte(&self.text, self.cursor);
        &self.text[..end]
    }

    pub fn set(&mut self, s: impl Into<String>) {
        self.text = s.into();
        self.cursor = self.text.chars().count();
        self.anchor = None;
        self.high = None;
        self.undo_stack.clear();
        self.redo_stack.clear();
    }

    /// Takes the content, leaving the input empty.
    pub fn take(&mut self) -> String {
        self.cursor = 0;
        self.anchor = None;
        self.high = None;
        self.undo_stack.clear();
        self.redo_stack.clear();
        std::mem::take(&mut self.text)
    }

    /// Length in `char`s.
    pub fn char_len(&self) -> usize {
        self.text.chars().count()
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot { text: self.text.clone(), cursor: self.cursor, anchor: self.anchor }
    }

    fn push_undo(&mut self) {
        let snap = self.snapshot();
        if self.undo_stack.back() == Some(&snap) {
            return;
        }
        if self.undo_stack.len() >= MAX_UNDO {
            self.undo_stack.pop_front();
        }
        self.undo_stack.push_back(snap);
        self.redo_stack.clear();
    }

    fn apply_snapshot(&mut self, snap: Snapshot) {
        self.text = snap.text;
        self.cursor = snap.cursor.min(self.char_len());
        self.anchor = snap.anchor.map(|a| a.min(self.char_len())).filter(|a| *a != self.cursor);
        self.high = None;
    }

    /// Deletes the active selection without recording undo (caller records first).
    fn delete_selection_raw(&mut self) -> bool {
        let Some((start, end)) = self.selection() else { return false };
        let b0 = char_to_byte(&self.text, start);
        let b1 = char_to_byte(&self.text, end);
        self.text.replace_range(b0..b1, "");
        self.cursor = start;
        self.anchor = None;
        true
    }

    /// Handles one UTF-16 unit; returns whether the text changed. Control codes are ignored.
    pub fn push_unit(&mut self, u: u16) -> bool {
        if (0xD800..0xDC00).contains(&u) {
            self.high = Some(u);
            return false;
        }
        let ch = match self.high.take() {
            Some(h) => char::decode_utf16([h, u]).next().and_then(Result::ok),
            None => char::from_u32(u as u32),
        };
        match ch {
            Some(c) if !c.is_control() => self.insert_char(c),
            _ => false,
        }
    }

    /// Inserts `c` at the caret (replacing any selection); `false` at the length cap.
    pub fn insert_char(&mut self, c: char) -> bool {
        if self.selection().is_none() && self.char_len() >= MAX_CHARS {
            return false;
        }
        self.push_undo();
        self.delete_selection_raw();
        let byte = char_to_byte(&self.text, self.cursor);
        self.text.insert(byte, c);
        self.cursor += 1;
        self.anchor = None;
        true
    }

    /// Pastes the first line of `s` at the caret (replacing any active selection).
    pub fn paste(&mut self, s: &str) -> bool {
        let clean: String = s.lines().next().unwrap_or("").chars().filter(|c| !c.is_control()).collect();
        if clean.is_empty() {
            return false;
        }
        let sel_len = self.selection().map_or(0, |(a, b)| b - a);
        let room = MAX_CHARS.saturating_sub(self.char_len().saturating_sub(sel_len));
        let clipped: String = clean.chars().take(room).collect();
        if clipped.is_empty() && sel_len == 0 {
            return false;
        }
        self.push_undo();
        self.delete_selection_raw();
        let inserted = clipped.chars().count();
        let byte = char_to_byte(&self.text, self.cursor);
        self.text.insert_str(byte, &clipped);
        self.cursor += inserted;
        self.anchor = None;
        inserted > 0 || sel_len > 0
    }

    pub fn backspace(&mut self) -> bool {
        if self.selection().is_some() {
            self.push_undo();
            return self.delete_selection_raw();
        }
        if self.cursor == 0 {
            return false;
        }
        self.push_undo();
        let end = char_to_byte(&self.text, self.cursor);
        let start = char_to_byte(&self.text, self.cursor - 1);
        self.text.replace_range(start..end, "");
        self.cursor -= 1;
        self.anchor = None;
        true
    }

    /// Deletes the trailing word before the caret (or active selection).
    pub fn backspace_word(&mut self) -> bool {
        if self.selection().is_some() {
            self.push_undo();
            return self.delete_selection_raw();
        }
        if self.cursor == 0 {
            return false;
        }
        let prev = prev_word_boundary(&self.text, self.cursor);
        if prev == self.cursor {
            return false;
        }
        self.push_undo();
        let b0 = char_to_byte(&self.text, prev);
        let b1 = char_to_byte(&self.text, self.cursor);
        self.text.replace_range(b0..b1, "");
        self.cursor = prev;
        self.anchor = None;
        true
    }

    pub fn delete_forward(&mut self, word: bool) -> bool {
        if self.selection().is_some() {
            self.push_undo();
            return self.delete_selection_raw();
        }
        let len = self.char_len();
        if self.cursor >= len {
            return false;
        }
        let next = if word { next_word_boundary(&self.text, self.cursor) } else { self.cursor + 1 };
        if next <= self.cursor {
            return false;
        }
        self.push_undo();
        let b0 = char_to_byte(&self.text, self.cursor);
        let b1 = char_to_byte(&self.text, next);
        self.text.replace_range(b0..b1, "");
        self.anchor = None;
        true
    }

    pub fn move_left(&mut self, word: bool, select: bool) -> bool {
        if !select && !word {
            if let Some((start, _)) = self.selection() {
                self.cursor = start;
                self.anchor = None;
                return true;
            }
        }
        let target = if word {
            prev_word_boundary(&self.text, self.cursor)
        } else {
            self.cursor.saturating_sub(1)
        };
        self.move_to(target, select)
    }

    pub fn move_right(&mut self, word: bool, select: bool) -> bool {
        if !select && !word {
            if let Some((_, end)) = self.selection() {
                self.cursor = end;
                self.anchor = None;
                return true;
            }
        }
        let target = if word {
            next_word_boundary(&self.text, self.cursor)
        } else {
            (self.cursor + 1).min(self.char_len())
        };
        self.move_to(target, select)
    }

    pub fn move_home(&mut self, select: bool) -> bool {
        self.move_to(0, select)
    }

    pub fn move_end(&mut self, select: bool) -> bool {
        self.move_to(self.char_len(), select)
    }

    pub fn set_cursor(&mut self, idx: usize, select: bool) -> bool {
        let clamped = idx.min(self.char_len());
        self.move_to(clamped, select)
    }

    pub fn select_all(&mut self) -> bool {
        let len = self.char_len();
        if len == 0 {
            return false;
        }
        self.anchor = Some(0);
        self.cursor = len;
        true
    }

    pub fn select_word_at(&mut self, idx: usize) -> bool {
        let len = self.char_len();
        if len == 0 {
            return false;
        }
        let pos = idx.min(len);
        let chars: Vec<char> = self.text.chars().collect();
        let probe = if pos < len { pos } else { pos - 1 };
        let is_word = is_word_char(chars[probe]);
        let mut start = probe;
        while start > 0 && is_word_char(chars[start - 1]) == is_word {
            start -= 1;
        }
        let mut end = probe + 1;
        while end < len && is_word_char(chars[end]) == is_word {
            end += 1;
        }
        self.anchor = Some(start);
        self.cursor = end;
        true
    }

    pub fn cut(&mut self) -> Option<String> {
        let text = self.selected_text()?.to_string();
        self.push_undo();
        self.delete_selection_raw();
        Some(text)
    }

    pub fn undo(&mut self) -> bool {
        let Some(prev) = self.undo_stack.pop_back() else { return false };
        self.redo_stack.push(self.snapshot());
        self.apply_snapshot(prev);
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(next) = self.redo_stack.pop() else { return false };
        if self.undo_stack.len() >= MAX_UNDO {
            self.undo_stack.pop_front();
        }
        self.undo_stack.push_back(self.snapshot());
        self.apply_snapshot(next);
        true
    }

    fn move_to(&mut self, target: usize, select: bool) -> bool {
        let old = (self.cursor, self.anchor);
        if select {
            if self.anchor.is_none() {
                self.anchor = Some(self.cursor);
            }
            self.cursor = target;
            if self.anchor == Some(self.cursor) {
                self.anchor = None;
            }
        } else {
            self.cursor = target;
            self.anchor = None;
        }
        old != (self.cursor, self.anchor)
    }
}

fn char_to_byte(s: &str, char_idx: usize) -> usize {
    s.char_indices().nth(char_idx).map_or(s.len(), |(b, _)| b)
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn prev_word_boundary(s: &str, cursor: usize) -> usize {
    let chars: Vec<char> = s.chars().collect();
    let mut i = cursor.min(chars.len());
    while i > 0 && chars[i - 1].is_whitespace() {
        i -= 1;
    }
    if i == 0 {
        return 0;
    }
    let word = is_word_char(chars[i - 1]);
    while i > 0 && !chars[i - 1].is_whitespace() && is_word_char(chars[i - 1]) == word {
        i -= 1;
    }
    i
}

fn next_word_boundary(s: &str, cursor: usize) -> usize {
    let chars: Vec<char> = s.chars().collect();
    let len = chars.len();
    let mut i = cursor.min(len);
    if i >= len {
        return len;
    }
    if !chars[i].is_whitespace() {
        let word = is_word_char(chars[i]);
        while i < len && !chars[i].is_whitespace() && is_word_char(chars[i]) == word {
            i += 1;
        }
    }
    while i < len && chars[i].is_whitespace() {
        i += 1;
    }
    i
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn surrogates_controls_and_backspace() {
        let mut t = TextInput::default();
        for u in "zażółć 😀".encode_utf16() {
            t.push_unit(u);
        }
        assert_eq!(t.text(), "zażółć 😀");
        assert_eq!(t.cursor(), 8);
        assert!(!t.push_unit(0x08));
        assert!(!t.push_unit(0x7F));
        assert!(t.backspace());
        assert_eq!(t.text(), "zażółć ");
        assert_eq!(t.cursor(), 7);
        // A lone low surrogate is dropped.
        assert!(!t.push_unit(0xDC00));
    }

    #[test]
    fn word_delete_and_paste() {
        let mut t = TextInput::default();
        t.set("open the  hub  ");
        assert!(t.backspace_word());
        assert_eq!(t.text(), "open the  ");
        t.backspace_word();
        t.backspace_word();
        assert_eq!(t.text(), "");
        assert!(!t.backspace_word());
        assert!(t.paste("one\ttwo\nthree"));
        assert_eq!(t.take(), "onetwo");
        assert_eq!(t.text(), "");
    }

    #[test]
    fn arrow_navigation_middle_insert_and_selection() {
        let mut t = TextInput::default();
        t.set("hello world");
        assert!(t.move_left(true, false));
        assert_eq!(t.prefix_before_cursor(), "hello ");
        assert!(t.insert_char('X'));
        assert_eq!(t.text(), "hello Xworld");
        assert!(t.move_right(false, true));
        assert_eq!(t.selected_text(), Some("w"));
        assert!(t.delete_forward(false));
        assert_eq!(t.text(), "hello Xorld");
        assert!(t.move_home(false));
        assert_eq!(t.cursor(), 0);
        assert!(t.delete_forward(true));
        assert_eq!(t.text(), "Xorld");
    }

    #[test]
    fn select_all_cut_undo_redo_and_word_select() {
        let mut t = TextInput::default();
        t.set("alpha beta gamma");
        assert!(t.select_word_at(7));
        assert_eq!(t.selected_text(), Some("beta"));
        assert_eq!(t.cut().as_deref(), Some("beta"));
        assert_eq!(t.text(), "alpha  gamma");
        assert!(t.undo());
        assert_eq!(t.text(), "alpha beta gamma");
        assert!(t.redo());
        assert_eq!(t.text(), "alpha  gamma");
        assert!(t.select_all());
        assert_eq!(t.selection(), Some((0, 12)));
        assert!(t.paste("replaced"));
        assert_eq!(t.text(), "replaced");
    }

    #[test]
    fn length_cap_and_clamped_cursor() {
        let mut t = TextInput::default();
        t.set("x".repeat(MAX_CHARS));
        assert!(!t.insert_char('y'));
        assert!(!t.paste("more"));
        assert!(t.set_cursor(0, false) && t.set_cursor(10_000, false));
        assert_eq!(t.cursor(), MAX_CHARS);
        assert_eq!(t.char_len(), MAX_CHARS);
        assert!(t.select_all() && t.paste("ok"));
        assert_eq!(t.text(), "ok");
    }
}
