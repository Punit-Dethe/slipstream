//! One transient notification for the desktop window.
use std::{cell::RefCell, rc::Rc, time::{Duration, Instant}};

use slint::{ComponentHandle, SharedString, Timer, TimerMode, Weak};

use crate::{MainWindow, NotificationState};

const INFO_DURATION: Duration = Duration::from_millis(2800);
const ERROR_DURATION: Duration = Duration::from_secs(7);
const ERROR_MINIMUM: Duration = Duration::from_millis(1400);

#[derive(Clone, Debug, PartialEq, Eq)]
struct Notice {
    text: SharedString,
    error: bool,
}

#[derive(Default)]
struct Notices {
    current: Option<Notice>,
    next: Option<Notice>,
    elapsed: Duration,
    hovered: bool,
}

impl Notices {
    fn push(&mut self, notice: Notice) {
        if self.current.as_ref().is_some_and(|current| current.error)
            && !notice.error && self.elapsed < ERROR_MINIMUM
        {
            self.next = Some(notice);
            return;
        }
        self.current = Some(notice);
        self.next = None;
        self.elapsed = Duration::ZERO;
    }

    fn dismiss(&mut self) {
        self.current = self.next.take();
        self.elapsed = Duration::ZERO;
    }

    fn advance(&mut self, delta: Duration) {
        let Some(current) = &self.current else { return };
        if self.hovered {
            return;
        }
        self.elapsed += delta;
        let duration = if current.error {
            if self.next.is_some() { ERROR_MINIMUM } else { ERROR_DURATION }
        } else {
            INFO_DURATION
        };
        if self.elapsed >= duration {
            self.dismiss();
        }
    }
}

struct Presenter {
    notices: RefCell<Notices>,
    measured_at: RefCell<Instant>,
    timer: Timer,
    window: Weak<MainWindow>,
}

impl Presenter {
    fn advance(&self) {
        let now = Instant::now();
        let previous = self.measured_at.replace(now);
        self.notices.borrow_mut().advance(now.saturating_duration_since(previous));
    }

    fn sync(self: &Rc<Self>) {
        let (current, hovered) = {
            let notices = self.notices.borrow();
            (notices.current.clone(), notices.hovered)
        };
        if let Some(window) = self.window.upgrade() {
            let ui = window.global::<NotificationState>();
            if let Some(notice) = &current {
                ui.invoke_present(notice.text.clone(), notice.error);
            } else {
                ui.set_open(false);
            }
        }
        if hovered || current.is_none() {
            self.timer.stop();
        } else if !self.timer.running() {
            let weak = Rc::downgrade(self);
            self.timer.start(TimerMode::Repeated, Duration::from_millis(40), move || {
                if let Some(presenter) = weak.upgrade() {
                    presenter.advance();
                    presenter.sync();
                }
            });
        }
    }
}

pub fn attach(window: &MainWindow) {
    let presenter = Rc::new(Presenter {
        notices: RefCell::default(),
        measured_at: RefCell::new(Instant::now()),
        timer: Timer::default(),
        window: window.as_weak(),
    });
    let ui = window.global::<NotificationState>();
    let p = presenter.clone();
    ui.on_notify(move |text, error| {
        p.advance();
        p.notices.borrow_mut().push(Notice { text, error });
        p.sync();
    });
    let p = presenter.clone();
    ui.on_hover_changed(move |hovered| {
        p.advance();
        p.notices.borrow_mut().hovered = hovered;
        p.sync();
    });
    ui.on_dismiss(move || {
        presenter.advance();
        presenter.notices.borrow_mut().dismiss();
        presenter.sync();
    });
}

pub fn show(window: &Weak<MainWindow>, text: impl Into<SharedString>, error: bool) {
    if let Some(window) = window.upgrade() {
        window.global::<NotificationState>().invoke_notify(text.into(), error);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn notice(text: &str, error: bool) -> Notice {
        Notice { text: text.into(), error }
    }

    #[test]
    fn auto_dismiss_pauses_while_hovered() {
        let mut notices = Notices::default();
        notices.push(notice("Shortcut saved", false));
        notices.advance(Duration::from_secs(2));
        notices.hovered = true;
        notices.advance(Duration::from_secs(10));
        assert!(notices.current.is_some());
        notices.hovered = false;
        notices.advance(Duration::from_millis(799));
        assert!(notices.current.is_some());
        notices.advance(Duration::from_millis(1));
        assert!(notices.current.is_none());
    }

    #[test]
    fn replacement_and_identical_repeats_restart_timeout() {
        let mut notices = Notices::default();
        notices.push(notice("Copied", false));
        notices.advance(Duration::from_secs(2));
        notices.push(notice("Saved", false));
        notices.advance(Duration::from_secs(2));
        notices.push(notice("Saved", false));
        notices.advance(Duration::from_secs(2));
        assert_eq!(notices.current, Some(notice("Saved", false)));
        notices.advance(Duration::from_millis(800));
        assert!(notices.current.is_none());
    }

    #[test]
    fn errors_protect_their_minimum_display_and_only_keep_the_latest_success() {
        let mut notices = Notices::default();
        notices.push(notice("Disk full", true));
        notices.advance(Duration::from_millis(100));
        notices.push(notice("Copied", false));
        notices.push(notice("Shortcut saved", false));
        notices.advance(Duration::from_millis(1299));
        assert_eq!(notices.current, Some(notice("Disk full", true)));
        notices.advance(Duration::from_millis(1));
        assert_eq!(notices.current, Some(notice("Shortcut saved", false)));
        notices.push(notice("Could not save", true));
        notices.advance(INFO_DURATION);
        assert!(notices.current.is_some());
        notices.dismiss();
        assert!(notices.current.is_none());
    }
}
