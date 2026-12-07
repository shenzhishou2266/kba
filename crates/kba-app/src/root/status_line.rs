//! Transient status message with duplicate suppression and a five-second toast
//! lifetime.

use std::time::{Duration, Instant};

pub(crate) const STATUS_TOAST_DURATION: Duration = Duration::from_secs(5);

#[derive(Debug)]
pub(crate) struct StatusLine {
    message: Option<String>,
    /// Text that started the current timer. Both `clear` and expiry reset it,
    /// so the same text starts a fresh toast either way.
    last_message: Option<String>,
    since: Instant,
}

impl Default for StatusLine {
    fn default() -> Self {
        Self {
            message: None,
            last_message: None,
            since: Instant::now(),
        }
    }
}

impl StatusLine {
    /// Shows an ordinary notice. Identical text leaves the running timer alone.
    pub(crate) fn info(&mut self, text: impl Into<String>) -> bool {
        self.set(text.into())
    }

    /// Shows a failure. Identical text leaves the running timer alone, matching
    /// the old `report` behaviour.
    pub(crate) fn error(&mut self, text: impl Into<String>) -> bool {
        self.set(text.into())
    }

    fn set(&mut self, text: String) -> bool {
        if self.message.as_deref() == Some(text.as_str()) {
            return false;
        }
        self.message = Some(text);
        true
    }

    /// Hides the message after a user action and resets the timer baseline, so
    /// the same text starts a complete toast when it appears again.
    pub(crate) fn clear(&mut self) -> bool {
        if self.message.is_none() {
            return false;
        }
        self.message = None;
        self.last_message = None;
        true
    }

    /// Detects a changed message, restarting the timer, then expires the toast
    /// after [`STATUS_TOAST_DURATION`].
    pub(crate) fn tick(&mut self, now: Instant) -> bool {
        let mut changed = false;

        if self.message.is_some() && self.message != self.last_message {
            self.last_message = self.message.clone();
            self.since = now;
            changed = true;
        }

        if self.message.is_some()
            && now.saturating_duration_since(self.since) >= STATUS_TOAST_DURATION
        {
            self.message = None;
            self.last_message = None;
            changed = true;
        }

        changed
    }

    pub(crate) fn message(&self) -> Option<&str> {
        self.message.as_deref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_text_info_only_changes_once_and_does_not_restart_timer() {
        let start = Instant::now();
        let mut line = StatusLine::default();

        assert!(line.info("已加入歌单"));
        assert!(!line.info("已加入歌单"));
        assert!(line.tick(start));

        // A third identical notice is still not a change and must not move the
        // timer, so the toast expires on the original schedule.
        assert!(!line.info("已加入歌单"));
        assert!(!line.tick(start + Duration::from_millis(4_999)));
        assert_eq!(line.message(), Some("已加入歌单"));
        assert!(line.tick(start + Duration::from_millis(5_001)));
        assert_eq!(line.message(), None);
    }

    #[test]
    fn toast_survives_4999_ms_and_expires_after_5001_ms() {
        let start = Instant::now();
        let mut line = StatusLine::default();

        assert!(line.info("循环模式：列表循环"));
        assert!(line.tick(start));
        assert!(!line.tick(start + Duration::from_millis(4_999)));
        assert_eq!(line.message(), Some("循环模式：列表循环"));

        assert!(line.tick(start + Duration::from_millis(5_001)));
        assert_eq!(line.message(), None);
    }

    #[test]
    fn expired_text_can_appear_again() {
        let start = Instant::now();
        let mut line = StatusLine::default();

        assert!(line.info("录音已保存"));
        assert!(line.tick(start));
        assert!(line.tick(start + Duration::from_millis(5_001)));
        assert_eq!(line.message(), None);

        assert!(line.info("录音已保存"));
        assert!(line.tick(start + Duration::from_millis(5_002)));
        assert_eq!(line.message(), Some("录音已保存"));
    }

    #[test]
    fn error_dedups_identical_text() {
        let mut line = StatusLine::default();

        assert!(line.error("加载歌曲失败：磁盘错误"));
        assert!(!line.error("加载歌曲失败：磁盘错误"));
        assert_eq!(line.message(), Some("加载歌曲失败：磁盘错误"));
    }

    #[test]
    fn clear_resets_dedup_baseline_so_same_text_gets_full_toast() {
        let start = Instant::now();
        let mut line = StatusLine::default();

        assert!(line.info("已跳过前奏"));
        assert!(line.tick(start));
        assert!(line.clear());
        assert_eq!(line.message(), None);
        assert!(!line.clear());

        // The same text is accepted again and the first tick after it restarts
        // the timer, so it gets a complete five seconds.
        assert!(line.info("已跳过前奏"));
        let reshown = start + Duration::from_millis(1_000);
        assert!(line.tick(reshown));
        assert!(!line.tick(reshown + Duration::from_millis(4_999)));
        assert_eq!(line.message(), Some("已跳过前奏"));
        assert!(line.tick(reshown + Duration::from_millis(5_001)));
        assert_eq!(line.message(), None);
    }

    #[test]
    fn message_reflects_empty_and_set_states() {
        let mut line = StatusLine::default();
        assert_eq!(line.message(), None);

        assert!(line.info("正在保存录音…"));
        assert_eq!(line.message(), Some("正在保存录音…"));

        assert!(line.clear());
        assert_eq!(line.message(), None);
        assert!(!line.clear());
    }
}
