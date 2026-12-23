//! Prints matches.

use crate::agents::Label;
use crate::pattern::Pattern;
use crate::search::{Hit, Message};
use jiff::{Timestamp, ZonedDateTime, tz::TimeZone};
use serde::Serialize;
use std::io::{self, BufWriter, IsTerminal, StdoutLock, Write};
use std::ops::Not;

const DIM: &str = "2";
const RED: &str = "1;31";
const GREEN: &str = "32";
const YELLOW: &str = "33";
const CYAN: &str = "36";

pub struct Printer<'a> {
    pattern: &'a Pattern,
    json: bool,
    color: bool,
    /// How many characters to show on each side of a match, or 0 for all.
    context: usize,
    /// Marks the match, which without color looks like the messages around it.
    marked: bool,
    count: usize,
    out: BufWriter<StdoutLock<'static>>,
}

/// What --json prints for a match.
#[derive(Serialize)]
struct JsonHit<'a> {
    time: Option<String>,
    agent: &'static str,
    project: &'a str,
    session: String,
    #[serde(flatten)]
    message: JsonMessage<'a>,
    before: Vec<JsonMessage<'a>>,
    after: Vec<JsonMessage<'a>>,
    /// Only shown if so: because the session was deleted, or this message in it was edited.
    #[serde(skip_serializing_if = "Not::not")]
    only_in_index: bool,
}

#[derive(Serialize)]
struct JsonMessage<'a> {
    kind: &'static str,
    role: Option<&'static str>,
    text: &'a str,
}

impl<'a> From<&'a Message> for JsonMessage<'a> {
    fn from(message: &'a Message) -> JsonMessage<'a> {
        let role = (message.role != Label::Chat).then(|| message.role.name());
        JsonMessage { kind: message.kind.name(), role, text: &message.text }
    }
}

impl Printer<'_> {
    pub fn new(
        pattern: &Pattern,
        json: bool,
        color: bool,
        context: usize,
        marked: bool,
    ) -> Printer<'_> {
        Printer {
            pattern,
            json,
            color,
            context,
            marked,
            count: 0,
            out: BufWriter::new(io::stdout().lock()),
        }
    }

    pub fn print(&mut self, hit: &Hit) -> io::Result<()> {
        self.count += 1;
        if self.json {
            self.print_json(hit)?;
        } else {
            self.print_text(hit)?;
        }
        if io::stdout().is_terminal() { self.out.flush() } else { Ok(()) }
    }

    fn print_json(&mut self, hit: &Hit) -> io::Result<()> {
        let time = hit.time.and_then(local).map(|time| {
            let format = if time.subsec_nanosecond() == 0 {
                "%Y-%m-%dT%H:%M:%S%:z"
            } else {
                "%Y-%m-%dT%H:%M:%S%.6f%:z"
            };
            time.strftime(format).to_string()
        });
        let line = JsonHit {
            time,
            agent: hit.session.agent.name,
            project: &hit.session.project,
            session: if hit.line > 0 { hit.line.to_string() } else { hit.session.id.clone() },
            message: JsonMessage::from(&hit.message),
            before: hit.before.iter().map(JsonMessage::from).collect(),
            after: hit.after.iter().map(JsonMessage::from).collect(),
            only_in_index: hit.gone,
        };
        writeln!(self.out, "{}", sonic_rs::to_string(&line)?)
    }

    fn print_text(&mut self, hit: &Hit) -> io::Result<()> {
        let (session, time) = (
            hit.session,
            hit.time
                .and_then(local)
                .map(|time| time.strftime("%Y-%m-%d %H:%M").to_string())
                .unwrap_or_default(),
        );
        let header = match hit.line {
            0 => format!(
                "── {time} | {} | {} | session:{}{} ──",
                session.agent.name,
                session.project,
                start(&session.id, 8),
                if hit.gone { " | only in the index" } else { "" }
            ),
            line => format!("── {time} | {}:{line} ──", session.project),
        };
        if self.count > 1 {
            writeln!(self.out)?;
        }
        writeln!(self.out, "{}", self.painted(DIM, &header))?;
        for message in &hit.before {
            self.print_context(message)?;
        }
        let (mut text, mut end) = (String::new(), 0);
        let shown = self.shown(&hit.message.text);
        for found in self.pattern.find(&shown) {
            text += &shown[end..found.start];
            end = found.end;
            text += &self.painted(RED, &shown[found]);
        }
        let marker = if self.marked { ">" } else { " " };
        writeln!(self.out, "{marker} {}{text}{}", self.tag(&hit.message), &shown[end..])?;
        for message in &hit.after {
            self.print_context(message)?;
        }
        Ok(())
    }

    fn print_context(&mut self, message: &Message) -> io::Result<()> {
        let line = format!("{}{}", self.tag(message), self.shown(&message.text));
        writeln!(self.out, "  {}", self.painted(DIM, &line))
    }

    /// Who a message is from. The messages of chat logs have that in their text.
    fn tag(&self, message: &Message) -> String {
        let label = if message.kind == Label::Thinking { message.kind } else { message.role };
        let color = match label {
            Label::Chat => return String::new(),
            Label::User => GREEN,
            Label::Assistant => CYAN,
            Label::Tool | Label::Thinking | Label::System => YELLOW,
        };
        self.painted(color, &format!("[{}]", label.name())) + " "
    }

    /// The part of a text around its first match, on one line.
    fn shown(&self, text: &str) -> String {
        if self.context == 0 {
            return text.replace('\n', " ");
        }
        let after = |place: usize, count| {
            text[place..].char_indices().nth(count).map_or(text.len(), |(i, _)| place + i)
        };
        let (from, to) = match self.pattern.find(text).next() {
            Some(found) => (
                text[..found.start]
                    .char_indices()
                    .rev()
                    .nth(self.context - 1)
                    .map_or(0, |(i, _)| i),
                after(found.end, self.context),
            ),
            None => (0, after(0, 2 * self.context)),
        };
        let dots = |cut: bool| if cut { "..." } else { "" };
        format!("{}{}{}", dots(from > 0), &text[from..to], dots(to < text.len())).replace('\n', " ")
    }

    fn painted(&self, color: &str, text: &str) -> String {
        if self.color { format!("\x1b[{color}m{text}\x1b[0m") } else { text.to_owned() }
    }

    /// Prints how many matches there were, and returns it.
    pub fn finish(mut self) -> io::Result<usize> {
        match self.count {
            _ if self.json => {}
            0 => writeln!(self.out, "No matches found.")?,
            count => writeln!(self.out, "\n{}", self.painted(DIM, &format!("{count} match(es)")))?,
        }
        self.out.flush()?;
        Ok(self.count)
    }
}

fn local(time: i64) -> Option<ZonedDateTime> {
    Some(Timestamp::from_microsecond(time).ok()?.to_zoned_datetime(TimeZone::system()))
}

fn start(text: &str, characters: usize) -> &str {
    text.char_indices().nth(characters).map_or(text, |(end, _)| &text[..end])
}

/// A number with a comma after each group of three digits.
pub fn grouped(number: usize) -> String {
    let digits = number.to_string();
    let groups: Vec<&str> = digits
        .as_bytes()
        .rchunks(3)
        .rev()
        .filter_map(|group| std::str::from_utf8(group).ok())
        .collect();
    groups.join(",")
}
