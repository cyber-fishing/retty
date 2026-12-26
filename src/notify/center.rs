//! In-memory notification center retaining recent alerts beyond the transient floating HUD.
//!
//! `NotifyCore` owns edge-triggered alerting, cooldowns, and the 3-card floating HUD window;
//! `NotificationCenter` archives every emitted alert so bursts (>3) and expired cards are never
//! silently lost and can be reviewed, jumped to, marked read, or cleared from the right drawer.

use std::time::Instant;

use crate::core::notify::{AlertItem, AlertKind};

pub const MAX_NOTIFICATION_HISTORY: usize = 100;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotificationRecord {
    pub id: u64,
    pub session_id: usize,
    pub page_id: String,
    pub machine_name: String,
    pub tab_title: String,
    pub agent_name: Option<String>,
    pub kind: AlertKind,
    pub received_at: Instant,
    pub unread: bool,
}

#[derive(Default)]
pub struct NotificationCenter {
    records: Vec<NotificationRecord>,
    last_recorded_id: u64,
}

impl NotificationCenter {
    pub fn records(&self) -> &[NotificationRecord] {
        &self.records
    }

    pub fn unread_count(&self) -> usize {
        self.records.iter().filter(|r| r.unread).count()
    }

    /// Number of unread archived notifications not currently visible in `visible_alerts`.
    pub fn hidden_unread_count(&self, visible_alerts: &[AlertItem]) -> usize {
        self.records
            .iter()
            .filter(|r| r.unread && !visible_alerts.iter().any(|a| a.id == r.id))
            .count()
    }

    pub fn find(&self, id: u64) -> Option<&NotificationRecord> {
        self.records.iter().find(|r| r.id == id)
    }

    /// Ingests newly emitted alerts (monotonic IDs) in chronological order, newest first.
    pub fn record_alerts(&mut self, alerts: &[AlertItem], now: Instant) -> bool {
        let mut fresh: Vec<&AlertItem> = alerts
            .iter()
            .filter(|item| item.id > self.last_recorded_id)
            .collect();
        if fresh.is_empty() {
            return false;
        }
        fresh.sort_by_key(|item| item.id);
        for item in fresh {
            self.last_recorded_id = self.last_recorded_id.max(item.id);
            let single_line_title = item
                .tab_title
                .lines()
                .next()
                .unwrap_or_default()
                .trim()
                .to_owned();
            // Keep one live unread entry per session so repeated status flips stay tidy
            // while preserving distinct older history once read.
            if let Some(pos) = self
                .records
                .iter()
                .position(|r| r.unread && r.session_id == item.session_id && r.kind == item.kind)
            {
                self.records.remove(pos);
            }
            self.records.insert(
                0,
                NotificationRecord {
                    id: item.id,
                    session_id: item.session_id,
                    page_id: item.page_id.clone(),
                    machine_name: item.machine_name.clone(),
                    tab_title: single_line_title,
                    agent_name: item.agent_name.clone(),
                    kind: item.kind,
                    received_at: now,
                    unread: true,
                },
            );
        }
        if self.records.len() > MAX_NOTIFICATION_HISTORY {
            self.records.truncate(MAX_NOTIFICATION_HISTORY);
        }
        true
    }

    pub fn mark_read(&mut self, id: u64) -> bool {
        let mut changed = false;
        for record in &mut self.records {
            if record.id == id && record.unread {
                record.unread = false;
                changed = true;
            }
        }
        changed
    }

    pub fn mark_session_read(&mut self, session_id: usize) -> bool {
        let mut changed = false;
        for record in &mut self.records {
            if record.session_id == session_id && record.unread {
                record.unread = false;
                changed = true;
            }
        }
        changed
    }

    pub fn mark_all_read(&mut self) -> bool {
        let mut changed = false;
        for record in &mut self.records {
            if record.unread {
                record.unread = false;
                changed = true;
            }
        }
        changed
    }

    #[cfg_attr(not(unix), allow(dead_code))]
    pub fn remove_session(&mut self, session_id: usize) -> bool {
        let before = self.records.len();
        self.records.retain(|r| r.session_id != session_id);
        self.records.len() != before
    }

    pub fn remove(&mut self, id: u64) -> bool {
        let before = self.records.len();
        self.records.retain(|r| r.id != id);
        self.records.len() != before
    }

    pub fn clear(&mut self) -> bool {
        if self.records.is_empty() {
            return false;
        }
        self.records.clear();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn alert(id: u64, session_id: usize, kind: AlertKind) -> AlertItem {
        AlertItem {
            id,
            session_id,
            page_id: "page-1".into(),
            machine_name: "gpu".into(),
            tab_title: format!("tab-{session_id}\n/home/hw/project"),
            agent_name: Some("Claude".into()),
            kind,
            created_at: id as f64,
            expires_at: id as f64 + 6.0,
        }
    }

    #[test]
    fn retains_burst_beyond_hud_limit_and_tracks_hidden_unread() {
        let now = Instant::now();
        let mut center = NotificationCenter::default();
        for i in 1..=5u64 {
            center.record_alerts(&[alert(i, i as usize, AlertKind::Done)], now);
        }
        assert_eq!(center.records().len(), 5);
        assert_eq!(center.unread_count(), 5);
        // Subtitle newlines stripped to clean single-line tab title.
        assert_eq!(center.records()[0].tab_title, "tab-5");

        // Suppose only the 3 newest are visible on HUD -> 2 hidden unread.
        let visible = vec![
            alert(5, 5, AlertKind::Done),
            alert(4, 4, AlertKind::Done),
            alert(3, 3, AlertKind::Done),
        ];
        assert_eq!(center.hidden_unread_count(&visible), 2);

        assert!(center.mark_session_read(2));
        assert_eq!(center.unread_count(), 4);
        assert_eq!(center.hidden_unread_count(&visible), 1);

        assert!(center.mark_all_read());
        assert_eq!(center.unread_count(), 0);
        assert_eq!(center.records().len(), 5);

        assert!(center.remove(3));
        assert_eq!(center.records().len(), 4);
        assert!(center.remove_session(2));
        assert_eq!(center.records().len(), 3);
        assert!(!center.remove_session(2));
        assert!(center.clear());
        assert!(center.records().is_empty());
    }
}
