//! Leaves out text that another program only *passes through* the clipboard.
//!
//! Speech-to-text apps, text expanders and the like put their text on the clipboard, press
//! Ctrl+V, and put back what was there before. Neither write is a copy the user made. Well-behaved
//! apps mark both writes "do not record"; this handles the ones that do not, without a list of
//! names:
//!
//! - A copy the user makes comes from the program in front. It is captured at once, always.
//! - Text written by a program that is *not* in front waits for [`PUT_BACK`]. If what was there
//!   before comes back meanwhile, both writes are dropped. Otherwise it is captured as usual.
//!
//! Grain dictations carry their own marker and have their own collection, so they never wait.

use std::{
    collections::VecDeque,
    hash::{Hash, Hasher},
    time::{Duration, Instant},
};

use super::{RawSnapshot, SnapshotQueue};

/// How long a program gets to paste its text and put the old clipboard back.
pub(super) const PUT_BACK: Duration = Duration::from_millis(1500);
const MAX_WAITING: usize = 4;

/// What the clipboard held, as far as telling "the same again" needs it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Content {
    Unknown,
    Text(u64),
    Files(u64),
    /// A picture. Programs put them back re-encoded, so they only compare as a kind.
    Other,
}

impl Content {
    fn of(job: &RawSnapshot) -> Self {
        let end = job
            .text
            .chunks_exact(2)
            .position(|unit| unit == [0, 0])
            .map_or(job.text.len(), |units| units * 2);
        let mut hasher = std::hash::DefaultHasher::new();
        if !job.files.is_empty() {
            job.files.hash(&mut hasher);
            return Self::Files(hasher.finish());
        }
        if end == 0 {
            return Self::Other;
        }
        job.text[..end].hash(&mut hasher);
        Self::Text(hasher.finish())
    }
}

/// What [`SnapshotQueue::next`] came back with.
pub(super) enum Next {
    Job(RawSnapshot),
    TimedOut,
    Stopped,
}

/// Feeds the queue's writes to `capture` until the queue stops, leaving out the passed-through
/// ones. `put_back` is [`PUT_BACK`] outside tests.
pub(super) fn run(queue: &SnapshotQueue, put_back: Duration, mut capture: impl FnMut(RawSnapshot)) {
    let mut before = Content::Unknown;
    let mut waiting: VecDeque<(Instant, RawSnapshot)> = VecDeque::new();
    let mut hidden_until: Option<Instant> = None;
    loop {
        let job = match queue.next(waiting.front().map(|(until, _)| *until)) {
            Next::Stopped => return,
            Next::TimedOut => {
                if let Some((_, job)) = waiting.pop_front() {
                    before = Content::of(&job);
                    capture(job);
                }
                continue;
            }
            Next::Job(job) => job,
        };
        let now = Instant::now();
        if job.excluded {
            // The text was pasted and the old clipboard is back, marked as such; or the hidden
            // text itself, and the old clipboard comes back next.
            waiting.clear();
            hidden_until = Some(now + put_back);
            capture(job);
            continue;
        }
        let content = Content::of(&job);
        let background = !job.own && job.source.is_none() && job.grain_marker.is_empty();
        if background {
            let passing = !waiting.is_empty() || hidden_until.is_some_and(|until| now < until);
            if passing && content == before {
                waiting.clear();
                hidden_until = None;
                continue;
            }
            if matches!(content, Content::Text(_)) {
                // The same text again is one write in several steps: the later one has it all.
                waiting.retain(|(_, held)| Content::of(held) != content);
                if waiting.len() == MAX_WAITING {
                    if let Some((_, first)) = waiting.pop_front() {
                        capture(first);
                    }
                }
                waiting.push_back((now + put_back, job));
                continue;
            }
        }
        // Something the user did: whatever waited was not taken back.
        for (_, held) in waiting.drain(..) {
            capture(held);
        }
        hidden_until = None;
        if job.grain_marker.is_empty() {
            before = content;
        }
        if !job.own {
            capture(job);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::Arc, thread};

    const WAIT: Duration = Duration::from_millis(150);

    fn text(value: &str) -> RawSnapshot {
        RawSnapshot {
            text: value.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect(),
            ..Default::default()
        }
    }

    /// A copy made in the program in front.
    fn copied(value: &str) -> RawSnapshot {
        let own = super::super::SourceProcess::open(std::process::id()).expect("own process");
        RawSnapshot { source: Some((own, false)), ..text(value) }
    }

    fn hidden() -> RawSnapshot {
        RawSnapshot { excluded: true, ..Default::default() }
    }

    fn file(name: &str) -> RawSnapshot {
        RawSnapshot { files: vec![name.into()], ..text(name) }
    }

    fn picture() -> RawSnapshot {
        RawSnapshot { image: Some((true, vec![1])), ..Default::default() }
    }

    /// Runs the writes one after another; `None` waits until nothing can be put back any more.
    fn captured(writes: Vec<Option<RawSnapshot>>) -> Vec<String> {
        let queue = Arc::new(SnapshotQueue::default());
        let feeder = queue.clone();
        let feed = thread::spawn(move || {
            for write in writes {
                match write {
                    Some(job) => feeder.push(job),
                    None => thread::sleep(WAIT * 3),
                }
                thread::sleep(Duration::from_millis(5));
            }
            thread::sleep(WAIT * 2);
            feeder.stop();
        });
        let mut seen = Vec::new();
        run(&queue, WAIT, |job| {
            if !job.excluded {
                let name = if job.image.is_some() { "picture".into() } else { job.decode().text.unwrap_or_default() };
                seen.push(name);
            }
        });
        feed.join().unwrap();
        seen
    }

    #[test]
    fn text_pasted_by_a_background_app_and_put_back_is_left_out() {
        assert_eq!(
            captured(vec![Some(copied("mine")), Some(text("dictated")), Some(text("mine"))]),
            ["mine"]
        );
        // Two in a row before the old clipboard returns.
        assert_eq!(
            captured(vec![
                Some(copied("mine")),
                Some(text("one")),
                Some(text("two")),
                Some(text("mine")),
            ]),
            ["mine"]
        );
        // A picture was there before.
        assert_eq!(
            captured(vec![Some(picture()), Some(text("dictated")), Some(picture())]),
            ["picture"]
        );
        // So were files. Other files are something new.
        assert_eq!(
            captured(vec![Some(file("a")), Some(text("dictated")), Some(file("a"))]),
            ["a"]
        );
        assert_eq!(
            captured(vec![Some(file("a")), Some(text("script")), Some(file("b"))]),
            ["a", "script", "b"]
        );
    }

    #[test]
    fn half_marked_writes_are_left_out_too() {
        assert_eq!(
            captured(vec![Some(copied("mine")), Some(text("dictated")), Some(hidden())]),
            ["mine"]
        );
        assert_eq!(
            captured(vec![Some(copied("mine")), Some(hidden()), Some(text("mine"))]),
            ["mine"]
        );
    }

    #[test]
    fn a_clip_taken_from_the_shelf_counts_as_what_was_there() {
        let shelf = RawSnapshot { own: true, ..text("from the shelf") };
        assert_eq!(
            captured(vec![Some(shelf), Some(text("dictated")), Some(text("from the shelf"))]),
            Vec::<String>::new()
        );
    }

    #[test]
    fn background_text_that_stays_is_kept() {
        assert_eq!(
            captured(vec![Some(copied("mine")), Some(text("by a script")), None, Some(text("mine"))]),
            ["mine", "by a script", "mine"]
        );
        assert_eq!(
            captured(vec![Some(copied("a")), Some(text("script")), Some(copied("b"))]),
            ["a", "script", "b"]
        );
        // One write in several steps is one clip.
        assert_eq!(captured(vec![Some(text("same")), Some(text("same"))]), ["same"]);
    }

    #[test]
    fn copies_made_in_front_never_wait_and_grain_keeps_its_own() {
        let grain = RawSnapshot { grain_marker: b"{}".to_vec(), ..text("dictated in Grain") };
        assert_eq!(
            captured(vec![Some(copied("a")), Some(copied("b")), Some(copied("a")), Some(grain), Some(hidden())]),
            ["a", "b", "a", "dictated in Grain"]
        );
    }
}
