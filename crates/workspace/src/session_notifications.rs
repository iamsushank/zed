use std::sync::Arc;

use chrono::{DateTime, Local};
use gpui::{App, Context, EventEmitter, SharedString, Window};

const MAX_SESSION_NOTIFICATIONS: usize = 200;

#[derive(Clone)]
pub struct SessionNotificationAction {
    pub label: SharedString,
    pub run: Arc<dyn Fn(&mut Window, &mut App)>,
}

#[derive(Clone)]
pub struct SessionNotification {
    pub id: u64,
    pub time: DateTime<Local>,
    pub title: SharedString,
    pub message: Option<SharedString>,
    pub actions: Vec<SessionNotificationAction>,
    pub read: bool,
}

pub struct SessionNotificationLog {
    next_id: u64,
    entries: Vec<SessionNotification>,
}

pub enum SessionNotificationEvent {
    Updated,
}

impl EventEmitter<SessionNotificationEvent> for SessionNotificationLog {}

impl Default for SessionNotificationLog {
    fn default() -> Self {
        Self {
            next_id: 1,
            entries: Vec::new(),
        }
    }
}

impl SessionNotificationLog {
    pub fn entries(&self) -> &[SessionNotification] {
        &self.entries
    }

    pub fn unread_count(&self) -> usize {
        self.entries.iter().filter(|entry| !entry.read).count()
    }

    pub fn record(
        &mut self,
        title: impl Into<SharedString>,
        message: Option<SharedString>,
        actions: Vec<SessionNotificationAction>,
        cx: &mut Context<Self>,
    ) {
        let entry = SessionNotification {
            id: self.next_id,
            time: Local::now(),
            title: title.into(),
            message,
            actions,
            read: false,
        };
        self.next_id += 1;
        self.entries.insert(0, entry);
        self.entries.truncate(MAX_SESSION_NOTIFICATIONS);
        cx.emit(SessionNotificationEvent::Updated);
        cx.notify();
    }

    pub fn mark_all_read(&mut self, cx: &mut Context<Self>) {
        if self.entries.iter().all(|entry| entry.read) {
            return;
        }
        for entry in &mut self.entries {
            entry.read = true;
        }
        cx.emit(SessionNotificationEvent::Updated);
        cx.notify();
    }

    pub fn dismiss(&mut self, id: u64, cx: &mut Context<Self>) {
        let previous_len = self.entries.len();
        self.entries.retain(|entry| entry.id != id);
        if self.entries.len() != previous_len {
            cx.emit(SessionNotificationEvent::Updated);
            cx.notify();
        }
    }

    pub fn clear(&mut self, cx: &mut Context<Self>) {
        if self.entries.is_empty() {
            return;
        }
        self.entries.clear();
        cx.emit(SessionNotificationEvent::Updated);
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{AppContext as _, TestAppContext};

    #[gpui::test]
    fn records_newest_first_and_caps_at_two_hundred(cx: &mut TestAppContext) {
        let log = cx.new(|_| SessionNotificationLog::default());
        log.update(cx, |log, cx| {
            for index in 0..205 {
                log.record(format!("n{index}"), None, Vec::new(), cx);
            }
            assert_eq!(log.entries().len(), MAX_SESSION_NOTIFICATIONS);
            assert_eq!(log.entries()[0].title.as_ref(), "n204");
            assert_eq!(log.unread_count(), MAX_SESSION_NOTIFICATIONS);
            log.mark_all_read(cx);
            assert_eq!(log.unread_count(), 0);
            let first_id = log.entries()[0].id;
            log.dismiss(first_id, cx);
            assert_eq!(log.entries().len(), MAX_SESSION_NOTIFICATIONS - 1);
            log.clear(cx);
            assert!(log.entries().is_empty());
        });
    }
}
