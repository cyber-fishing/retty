//! Retty input extensions. Only report the keyboard flags actually encoded by
//! the frontend. Each Grid owns its stack (normal and alternate).
use alloc::vec::Vec;

// Rune's logical key events support disambiguation, report-all and associated
// text, but not alternate key codes or reliable press/repeat/release types.
const SUPPORTED_FLAGS: u16 = 0b0001_1001;

#[derive(Clone, Debug, Default)]
pub(crate) struct Keyboard {
    pub flags: u16,
    pub modify: u16,
    stack: Vec<u16>,
}

impl Keyboard {
    pub fn set(&mut self, prefix: u8, params: &vte::Params, op: char) -> bool {
        let mut fields = params.iter();
        let (Some(&[first]), second, None) =
            (fields.next(), fields.next(), fields.next())
        else {
            return false;
        };
        let enabled = first & SUPPORTED_FLAGS;
        match (prefix, op, second) {
            (b'>', 'u', None) => {
                if self.stack.len() == 32 {
                    self.stack.remove(0);
                }
                self.stack.push(self.flags);
                self.flags = enabled;
            }
            (b'<', 'u', None) => {
                let n = self
                    .stack
                    .len()
                    .saturating_sub(usize::from(first.max(1)) - 1);
                self.stack.truncate(n);
                self.flags = self.stack.pop().unwrap_or_default();
            }
            (b'=', 'u', None | Some([1])) => self.flags = enabled,
            (b'=', 'u', Some([2])) => self.flags |= enabled,
            (b'=', 'u', Some([3])) => self.flags &= !enabled,
            (b'>', 'm', Some([level @ 0..=2])) if first == 4 => {
                self.modify = *level
            }
            (b'>', 'm', None) if first == 4 => self.modify = 0,
            _ => return false,
        }
        true
    }
}

/// The printable part of the VT100 special graphics set.
pub(crate) fn graphics(c: char) -> char {
    const LINE: [char; 31] = [
        '◆', '▒', '␉', '␌', '␍', '␊', '°', '±', '␤', '␋', '┘', '┐', '┌', '└',
        '┼', '⎺', '⎻', '─', '⎼', '⎽', '├', '┤', '┴', '┬', '│', '≤', '≥', 'π',
        '≠', '£', '·',
    ];
    if ('\u{60}'..='~').contains(&c) {
        LINE[c as usize - 96]
    } else {
        c
    }
}
