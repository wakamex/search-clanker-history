//! Finds the entries that a search asks for in the sessions of every agent.

use crate::agents::{Entry, Label, Part, Session};
use crate::index::{Reader, parts};
use crate::parallel::in_parallel;
use crate::pattern::Pattern;
use anyhow::{Error, Result};
use std::cmp::Reverse;
use std::collections::{BTreeMap, VecDeque};
use std::io::ErrorKind;
use std::sync::atomic::{AtomicI64, Ordering};

pub struct Query {
    pub pattern: Pattern,
    pub tools: bool,
    pub thinking: bool,
    pub role: Option<Label>,
    pub since: Option<i64>,
    pub until: Option<i64>,
    /// How many entries to show before and after each match.
    pub before: usize,
    pub after: usize,
}

#[derive(Clone)]
pub struct Message {
    pub kind: Label,
    pub role: Label,
    pub text: String,
}

/// An entry that matches, and the ones around it.
pub struct Hit<'s> {
    pub session: &'s Session,
    pub time: Option<i64>,
    pub line: usize,
    pub message: Message,
    pub before: Vec<Message>,
    pub after: Vec<Message>,
    /// Whether the history no longer has it, so that only the index does.
    pub gone: bool,
}

impl From<&Entry<'_>> for Message {
    fn from(entry: &Entry) -> Message {
        Message { kind: entry.kind, role: entry.role, text: entry.text.to_string() }
    }
}

impl Query {
    fn shows(&self, kind: Label) -> bool {
        match kind {
            Label::Tool => self.tools,
            Label::Thinking => self.thinking,
            _ => true,
        }
    }

    fn accepts(&self, entry: &Entry, newer_than: i64) -> bool {
        self.role.is_none_or(|role| entry.role == role)
            && self.since.is_none_or(|since| entry.time.is_some_and(|time| time >= since))
            && self.until.is_none_or(|until| entry.time.is_some_and(|time| time <= until))
            && entry.time.unwrap_or_default() >= newer_than
            && (self.pattern.matches(&entry.text)
                || self.tools
                    && entry.input.split_terminator('\0').any(|given| self.pattern.matches(given)))
    }

    /// The matches in a session: all of them in its order, or the `limit` newest. Those older than
    /// `newer_than` are left out.
    fn search<'s>(
        &self,
        session: &'s Session,
        reader: &mut Reader,
        limit: usize,
        newer_than: i64,
    ) -> Result<Vec<Hit<'s>>> {
        // Those from `open` on still take in the entries after them.
        let (mut hits, mut open) = (Vec::<Hit>::new(), 0);
        let mut before = VecDeque::new();
        let mut visit = |entry: Entry| {
            if !self.shows(entry.kind) {
                return;
            }
            hits[open..].iter_mut().for_each(|hit| hit.after.push(Message::from(&entry)));
            if self.accepts(&entry, newer_than) {
                let before = before.iter().cloned().collect();
                hits.push(Hit {
                    session,
                    time: entry.time,
                    line: entry.line,
                    message: Message::from(&entry),
                    before,
                    after: Vec::new(),
                    gone: session.gone || entry.gone,
                });
            }
            while hits.get(open).is_some_and(|hit| hit.after.len() == self.after) {
                open += 1;
            }
            if open == hits.len() && open / 2 > limit {
                // Now and then, since a session can have more matches than fit in memory.
                keep_newest(&mut hits, limit);
                open = hits.len();
            }
            if self.before > 0 {
                if before.len() == self.before {
                    before.pop_front();
                }
                before.push_back(Message::from(&entry));
            }
        };
        match session.stored {
            Some(stored) => reader.read(stored.number, 0, &mut visit)?,
            None => {
                let mut part = Part { from: 0, containing: self.pattern.words.as_ref() };
                if self.before + self.after > 0 && part.containing.is_some() {
                    // The entries around a match can be in any record.
                    let mut found = false;
                    session.read(part, &mut |entry| {
                        found |= self.shows(entry.kind) && self.accepts(&entry, newer_than)
                    })?;
                    if !found {
                        return Ok(Vec::new());
                    }
                    part.containing = None;
                }
                session.read(part, &mut visit)?;
            }
        }
        Ok(hits)
    }

    /// Gives every match, session by session in their order.
    pub fn all<'s>(&self, sessions: &'s [Session], mut found: impl FnMut(Hit<'s>)) {
        let (mut unread, mut waiting, mut next) = (Unread::default(), BTreeMap::new(), 0);
        let search = |reader: &mut _, (i, part): (usize, &'s [Session])| {
            let search = |session| (session, self.search(session, reader, usize::MAX, i64::MIN));
            (i, part.iter().map(search).collect::<Vec<_>>())
        };
        in_parallel(
            parts(sessions).into_iter().enumerate(),
            || Reader::new(self.tools),
            search,
            |(i, results)| {
                waiting.insert(i, results);
                while let Some(results) = waiting.remove(&next) {
                    for (session, hits) in results {
                        unread.check(session, hits).into_iter().for_each(&mut found);
                    }
                    next += 1;
                }
            },
        );
        unread.report();
    }

    /// The newest matches, the oldest of them first.
    pub fn newest<'s>(&self, sessions: &'s [Session], limit: usize) -> Vec<Hit<'s>> {
        let newest = |part: &&[Session]| part.iter().map(|session| session.time).max();
        let mut newest_first = parts(sessions);
        newest_first.sort_by_key(|part| Reverse(newest(part)));
        let (mut unread, mut hits) = (Unread::default(), Vec::new());
        // Once there are enough matches, older ones than the oldest of them are not needed.
        let bar = AtomicI64::new(i64::MIN);
        let bar_now = || bar.load(Ordering::Relaxed);
        let candidates =
            newest_first.into_iter().take_while(|part| newest(part) >= Some(bar_now()));
        let search = |reader: &mut _, part: &'s [Session]| {
            let candidates = part.iter().rev().filter(|session| session.time >= bar_now());
            let search = |session| (session, self.search(session, reader, limit, bar_now()));
            candidates.map(search).collect::<Vec<_>>()
        };
        in_parallel(
            candidates,
            || Reader::new(self.tools),
            search,
            |results| {
                for (session, found) in results {
                    hits.extend(unread.check(session, found));
                }
                keep_newest(&mut hits, limit);
                if hits.len() == limit {
                    bar.store(
                        hits.first().and_then(|hit| hit.time).unwrap_or_default(),
                        Ordering::Relaxed,
                    );
                }
            },
        );
        unread.report();
        hits
    }
}

/// Leaves only the newest hits, ordered by time. Those without a time count as older, and go by
/// when their session changed.
fn keep_newest(hits: &mut Vec<Hit>, limit: usize) {
    fn age<'a>(hit: &'a Hit) -> (i64, i64, &'a str) {
        (hit.time.unwrap_or_default(), hit.session.time, &hit.session.key)
    }
    hits.sort_by(|a, b| age(a).cmp(&age(b)));
    hits.drain(..hits.len().saturating_sub(limit));
}

/// Which sessions could not be read, and why.
#[derive(Default)]
pub struct Unread(Vec<String>);

impl Unread {
    /// The hits, or none if the session could not be read.
    fn check<'s>(&mut self, session: &Session, hits: Result<Vec<Hit<'s>>>) -> Vec<Hit<'s>> {
        hits.unwrap_or_else(|error| {
            self.add(session, &error);
            Vec::new()
        })
    }

    /// Adds a session, unless it was deleted since it was listed.
    pub fn add(&mut self, session: &Session, error: &Error) {
        let deleted = error
            .downcast_ref::<std::io::Error>()
            .is_some_and(|error| error.kind() == ErrorKind::NotFound);
        if !deleted {
            self.0.push(format!("{}: {error}", session.key));
        }
    }

    pub fn report(&self) {
        if let Some(example) = self.0.first() {
            crate::warn(format!("cannot read {} session(s), such as {example}", self.0.len()));
        }
    }
}
