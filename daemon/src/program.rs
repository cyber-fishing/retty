//! The small part of OSC 7501 needed for a tab badge. No terminal-provided
//! label, message, command or URL crosses into application chrome.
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
}
