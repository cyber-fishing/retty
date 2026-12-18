//! Standard terminal program status protocols (`OSC 7501` and `OSC 9;4`) needed
//! for tab badges and edge-triggered notifications. No terminal-provided label,
//! message, command or URL crosses into application chrome.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

pub const REPLY: &[u8] =
    b"\x1b]7501;?:states=idle,working,done,blocked,error:kinds=permission,question,auth\x1b\\";

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Working,
    Done,
    Error,
    Blocked,
}

pub type Signal = (u64, State);

#[derive(Default)]
pub struct Reports {
    records: BTreeMap<String, Signal>,
    sequence: u64,
    reply: bool,
    answered: Option<Instant>,
}

impl Reports {
    pub fn current(&self) -> Option<Signal> {
        self.records
            .values()
            .copied()
            .max_by_key(|(seq, state)| (*state, *seq))
    }

    pub fn take_query(&mut self) -> bool {
        if !std::mem::take(&mut self.reply)
            || self
                .answered
                .is_some_and(|at| at.elapsed() < Duration::from_millis(250))
        {
            return false;
        }
        self.answered = Some(Instant::now());
        true
    }

    pub fn osc(&mut self, params: &[&[u8]]) {
        let body = match params {
            [b"133", b"A", ..] => {
                self.records
                    .retain(|_, (_, s)| matches!(s, State::Done | State::Error));
                return;
            }
            // ConEmu / Ghostty / iTerm2 / Windows Terminal / Antigravity / Claude Code
            // progress & waiting-state protocol: `OSC 9;4;<state>[;<progress>]`.
            [b"9", b"4"] | [b"9", b"4", b"0", ..] => {
                self.records.remove("_osc94");
                return;
            }
            [b"9", b"4", state, ..] => {
                let next = match state.trim_ascii() {
                    b"0" | b"" => {
                        self.records.remove("_osc94");
                        return;
                    }
                    b"1" | b"3" => State::Working,
                    b"2" => State::Error,
                    b"4" => State::Blocked,
                    _ => return,
                };
                if self.records.len() >= 64 && !self.records.contains_key("_osc94") {
                    return;
                }
                self.sequence = self.sequence.wrapping_add(1);
                self.records
                    .insert("_osc94".to_owned(), (self.sequence, next));
                return;
            }
            [b"7501", b"?"] => {
                self.reply = true;
                return;
            }
            [b"7501", body] if body.len() <= 8192 => *body,
            _ => return,
        };
        let Ok(body) = std::str::from_utf8(body) else {
            return;
        };
        let mut state = "";
        let mut id = "";
        for field in body.split(':') {
            let Some((key, value)) = field.split_once('=') else {
                continue;
            };
            let value = value.trim_ascii();
            match key.trim_ascii() {
                "state" => state = value,
                "id" => id = value,
                "title" | "msg"
                    if !crate::events::base64_decode(value.as_bytes()).is_some_and(|bytes| {
                        std::str::from_utf8(&bytes)
                            .is_ok_and(|text| !text.chars().any(char::is_control))
                    }) =>
                {
                    return;
                }
                _ => {}
            }
        }
        if !id.is_empty()
            && (id.split('/').count() > 8
                || !id.split('/').all(|part| {
                    (1..=32).contains(&part.len())
                        && part
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"_.-+".contains(&b))
                }))
        {
            return;
        }
        let next = match state {
            "working" => State::Working,
            "done" => State::Done,
            "blocked" => State::Blocked,
            "error" => State::Error,
            "idle" => {
                self.records.remove(id);
                return;
            }
            "clear" => {
                self.records.retain(|key, _| {
                    !id.is_empty()
                        && key != id
                        && !key
                            .strip_prefix(id)
                            .is_some_and(|tail| tail.starts_with('/'))
                });
                return;
            }
            _ => return,
        };
        if self.records.len() >= 64 && !self.records.contains_key(id) {
            return;
        }
        self.sequence = self.sequence.wrapping_add(1);
        self.records.insert(id.to_owned(), (self.sequence, next));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn statuses_are_scoped_and_unknown_or_untrusted_text_is_ignored() {
        let mut reports = Reports::default();
        reports.osc(&[b"7501", b"state=working:app=build"]);
        reports.osc(&[b"7501", b"id=a/b:state=blocked:kind=question"]);
        reports.osc(&[b"7501", b"id=ab:state=done"]);
        assert_eq!(reports.current(), Some((2, State::Blocked)));
        reports.osc(&[b"7501", b"state=clear:id=a"]);
        assert_eq!(reports.current(), Some((3, State::Done)));
        for invalid in [
            b"state=error:msg=Cg==".as_slice(),
            b"state=unknown",
            b"id=//:state=blocked",
            b"state=error:msg=!",
        ] {
            reports.osc(&[b"7501", invalid]);
        }
        assert_eq!(reports.current(), Some((3, State::Done)));
        reports.osc(&[b"7501", b"state=idle:id=ab"]);
        assert_eq!(reports.current(), Some((1, State::Working)));
        reports.osc(&[b"133", b"A"]);
        assert_eq!(reports.current(), None);
        reports.osc(&[b"7501", b"?"]);
        assert!(reports.take_query());
        reports.osc(&[b"7501", b"?"]);
        assert!(!reports.take_query());
    }

    #[test]
    fn osc94_progress_maps_working_blocked_error_and_clear() {
        let mut reports = Reports::default();
        // Indeterminate / normal progress -> Working
        reports.osc(&[b"9", b"4", b"3"]);
        assert_eq!(reports.current(), Some((1, State::Working)));
        reports.osc(&[b"9", b"4", b"1", b"42"]);
        assert_eq!(reports.current(), Some((2, State::Working)));
        // Paused / waiting for approval or user input -> Blocked
        reports.osc(&[b"9", b"4", b"4", b"0"]);
        assert_eq!(reports.current(), Some((3, State::Blocked)));
        // Error state -> Error
        reports.osc(&[b"9", b"4", b"2", b"100"]);
        assert_eq!(reports.current(), Some((4, State::Error)));
        // Clear -> Idle (removed)
        reports.osc(&[b"9", b"4", b"0"]);
        assert_eq!(reports.current(), None);
        // iTerm2 desktop notification `OSC 9;<message>` must not be misread as OSC 9;4.
        reports.osc(&[b"9", b"Task complete"]);
        assert_eq!(reports.current(), None);
        // Unknown state digit ignored.
        reports.osc(&[b"9", b"4", b"9"]);
        assert_eq!(reports.current(), None);
        // OSC 133;A shell prompt clears lingering OSC 9;4 Blocked/Working.
        reports.osc(&[b"9", b"4", b"4"]);
        assert_eq!(reports.current(), Some((5, State::Blocked)));
        reports.osc(&[b"133", b"A"]);
        assert_eq!(reports.current(), None);
    }
}
