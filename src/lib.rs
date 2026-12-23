//! Searches the session history of coding agents for keywords or patterns in their messages.

mod agents;
mod arguments;
mod chat;
mod index;
mod output;
mod pack;
mod parallel;
mod pattern;
mod search;
mod settings;
#[cfg(test)]
mod tests;

use agents::{AGENTS, Agent, Label, Session, now};
use anyhow::{Context, Result, bail};
use arguments::Arguments;
use clap::error::ErrorKind;
use clap::{CommandFactory, Parser};
use output::{Printer, grouped};
use pattern::Pattern;
use rayon::ThreadPoolBuilder;
use rayon::iter::{IntoParallelRefIterator, IntoParallelRefMutIterator, ParallelIterator};
use search::{Hit, Query};
use settings::{Settings, agent};
use sonic_rs::{Value, json};
use std::collections::HashSet;
use std::io::{self, IsTerminal};
use std::path::Path;
use std::process::{ExitCode, exit};
use std::thread;
use std::time::Instant;

/// Runs the command of a package. Unless the user has saved another choice, it searches the agent
/// the package is for, or if it is for none, every agent.
pub fn main(package: &str, agent: Option<&str>) -> ExitCode {
    let started = Instant::now();
    // Searches mostly wait for memory, so a second thread on the same core only gets in the way.
    let threads =
        num_cpus::get_physical().min(thread::available_parallelism().map_or(1, usize::from));
    let _ = ThreadPoolBuilder::new().num_threads(threads).build_global();
    match run(Arguments::parse(), package, agent, started) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(arguments: Arguments, package: &str, agent: Option<&str>, started: Instant) -> Result<()> {
    let searches = arguments.pattern.is_some() || !arguments.agent.is_empty();
    if arguments.version {
        let agents = default_agents(&Settings::read(), agent, |agent| agent.label);
        let version = env!("CARGO_PKG_VERSION");
        println!("{} {version} ({package}); default agents: {agents}", command());
        Ok(())
    } else if let Some(value) = &arguments.index {
        if searches || arguments.default_agents.is_some() {
            usage_error(
                "--index changes a setting, so it cannot be combined with a search, --agent or --default-agents",
            );
        }
        set_index(value, agent, started)
    } else if let Some(names) = &arguments.default_agents {
        if searches {
            usage_error(
                "--default-agents changes a setting, so it cannot be combined with a search or --agent",
            );
        }
        set_default_agents(names, agent)
    } else {
        search(arguments, agent, started)
    }
}

fn warn(message: String) {
    eprintln!("warning: {message}");
}

fn usage_error(message: &str) -> ! {
    Arguments::command().error(ErrorKind::ArgumentConflict, message).exit()
}

/// The name this program was started by.
fn command() -> String {
    let path = std::env::args().next().unwrap_or_default();
    Path::new(&path).file_name().unwrap_or_default().to_string_lossy().into_owned()
}

fn default_agents(
    settings: &Settings,
    package: Option<&str>,
    name: fn(&Agent) -> &'static str,
) -> String {
    let (agents, source) = settings.default_agents(package);
    let agents = agents.map(|agents| names(&agents, name));
    format!("{} ({source})", agents.unwrap_or_else(|| "every agent with history".into()))
}

fn names(agents: &[&'static Agent], name: fn(&Agent) -> &'static str) -> String {
    agents.iter().map(|agent| name(agent)).collect::<Vec<_>>().join(", ")
}

/// Shows the agents that are searched by default, after saving others, or removing the saved ones
/// with `reset`.
fn set_default_agents(names: &[String], package: Option<&str>) -> Result<()> {
    let mut settings = Settings::read();
    match names {
        [] => {}
        [name] if name == "reset" => settings.save("agents", Value::new_null())?,
        [name] if name == "all" => settings.save("agents", json!([name]))?,
        _ if names.iter().any(|name| name == "all" || name == "reset") => {
            usage_error("use 'all' or 'reset' alone, or a list of agents")
        }
        _ => {
            let names: Vec<_> = agents_named(names).iter().map(|agent| agent.name).collect();
            settings.save("agents", json!(names))?;
        }
    }
    println!("default agents: {}", default_agents(&settings, package, |agent| agent.name));
    println!("settings file: {}", settings::path().display());
    Ok(())
}

/// Makes the index, or brings it up to date, and uses it from now on; stops using it; or only shows
/// which it is.
fn set_index(value: &str, package: Option<&str>, started: Instant) -> Result<()> {
    let mut settings = Settings::read();
    let folder = index::folder().display().to_string();
    if value == "on" {
        let (agents, listed) = (with_history(settings.default_agents(package).0, &settings), now());
        index::update(&agents, &mut list(&agents), listed)
            .with_context(|| format!("cannot build the index in {folder}"))?;
        settings.save("index", json!(true))?;
    } else if value == "off" {
        settings.save("index", json!(false))?;
    }
    println!("index: {}", if settings.index() == Some(true) { "on" } else { "off" });
    if let Some((sessions, bytes)) = index::size() {
        let more = match value {
            "on" => format!(", after {:.1} seconds", started.elapsed().as_secs_f64()),
            "off" => ", which stay in its folder".into(),
            _ => String::new(),
        };
        println!("sessions: {}, in {:.1} MB{more}", grouped(sessions), bytes as f64 / 1e6);
    }
    println!("index folder: {folder}");
    println!("settings file: {}", settings::path().display());
    Ok(())
}

/// The agents with these names, each once.
fn agents_named(names: &[String]) -> Vec<&'static Agent> {
    let mut seen = HashSet::new();
    names.iter().filter(|name| seen.insert(*name)).filter_map(|name| agent(name)).collect()
}

/// Those of the agents, or of all of them, whose history is on this machine, if only in the index.
fn with_history(agents: Option<Vec<&'static Agent>>, settings: &Settings) -> Vec<&'static Agent> {
    let mut agents = agents.unwrap_or_else(|| AGENTS.to_vec());
    let indexed = match settings.index() {
        Some(true) => index::agents().unwrap_or_default(),
        _ => Vec::new(),
    };
    agents.retain(|agent| agent.has_history() || indexed.iter().any(|name| name == agent.name));
    agents
}

/// The agents to search, and what to say when nothing is found, if the default leaves some out.
fn agents_to_search(
    names: &[String],
    settings: &Settings,
    package: Option<&str>,
) -> Result<(Vec<&'static Agent>, Option<String>)> {
    let is_in = |agent: &Agent, agents: &[&Agent]| agents.iter().any(|it| it.name == agent.name);
    if !names.is_empty() {
        let mut missing = agents_named(names);
        let agents = with_history(Some(missing.clone()), settings);
        missing.retain(|agent| !is_in(agent, &agents));
        if !missing.is_empty() {
            bail!("no {} history found", self::names(&missing, |agent| agent.name));
        }
        return Ok((agents, None));
    }
    let (defaults, source) = settings.default_agents(package);
    let agents = with_history(defaults.clone(), settings);
    let mut others = with_history(None, settings);
    others.retain(|other| defaults.is_some() && !is_in(other, &agents));
    let hint = (!others.is_empty()).then(|| {
        let (others, command) = (self::names(&others, |agent| agent.label), command());
        format!(
            "not searched: {others}; the default agents come from the {source}, \
             use --agent or `{command} --default-agents all`"
        )
    });
    if agents.is_empty() {
        let missing =
            defaults.map_or("agent".into(), |agents| self::names(&agents, |agent| agent.name));
        bail!("no {missing} history found\n{}", hint.unwrap_or_default());
    }
    Ok((agents, hint))
}

/// The sessions that the agents' history has now, in order. There is a warning for an agent whose
/// history cannot be read.
fn list(agents: &[&'static Agent]) -> Vec<Session> {
    // Without history here, there can still be some in the index.
    let list =
        |agent: &&'static Agent| if agent.has_history() { (agent.list)() } else { Ok(Vec::new()) };
    let lists: Vec<_> = agents.par_iter().map(list).collect();
    let mut sessions = Vec::new();
    for (agent, list) in agents.iter().zip(lists) {
        sessions.extend(list.unwrap_or_else(|error| {
            let place = (agent.roots)().remove(0);
            warn(format!("cannot read {} history at {}: {error}", agent.name, place.display()));
            Vec::new()
        }));
    }
    order(&mut sessions, agents);
    sessions
}

/// Sorts sessions agent by agent, and each one's by when they last changed.
fn order(sessions: &mut [Session], agents: &[&'static Agent]) {
    let place = |session: &Session| agents.iter().position(|it| it.name == session.agent.name);
    sessions.sort_by(|a, b| (place(a), a.time, &a.key).cmp(&(place(b), b.time, &b.key)));
}

/// The sessions of the agents' history, and with an index also those that only it still has.
fn sessions_of(agents: &[&'static Agent], settings: &Settings) -> Vec<Session> {
    let listed = now();
    let mut sessions = list(agents);
    if settings.index() == Some(true) {
        if let Err(error) = index::update(agents, &mut sessions, listed) {
            warn(format!(
                "the index cannot be updated, so what it does not have is read from the history: \
                 {error}"
            ));
            index::use_as_it_is(agents, &mut sessions, listed);
        }
        order(&mut sessions, agents);
    }
    sessions
}

/// The chat logs named by --file, each once.
fn chat_logs(arguments: &Arguments) -> Result<Vec<Session>> {
    if !arguments.agent.is_empty() {
        usage_error("--file searches only the named files and cannot be combined with --agent");
    }
    if arguments.role.is_some()
        || arguments.tools
        || arguments.thinking
        || arguments.session.is_some()
    {
        usage_error(
            "-t, -s, --tools and --thinking apply to agent history; \
             match a sender in a chat log with ^NAME:",
        );
    }
    let missing: Vec<_> = arguments.file.iter().filter(|file| !file.is_file()).collect();
    if !missing.is_empty() {
        let missing: Vec<_> = missing.iter().map(|file| file.to_string_lossy()).collect();
        bail!("no such file: {}", missing.join(", "));
    }
    let mut seen = HashSet::new();
    let files = arguments.file.iter().filter(|file| seen.insert(*file));
    Ok(files.map(|file| chat::log(file)).collect())
}

fn search(arguments: Arguments, package: Option<&str>, started: Instant) -> Result<()> {
    let every_message = arguments.after.as_ref().map(|_| ".".to_owned());
    let pattern = arguments.pattern.clone().filter(|pattern| !pattern.is_empty()).or(every_message);
    let Some(pattern) = pattern else {
        let missing = ErrorKind::MissingRequiredArgument;
        Arguments::command().error(missing, "a search needs a pattern").exit()
    };
    let settings = Settings::read();
    let (mut sessions, hint) = if arguments.file.is_empty() {
        let (agents, hint) = agents_to_search(&arguments.agent, &settings, package)?;
        (sessions_of(&agents, &settings), hint)
    } else {
        (chat_logs(&arguments)?, None)
    };
    keep_wanted(&mut sessions, &arguments);

    let role = match arguments.role.as_deref() {
        Some("user") => Some(Label::User),
        Some(_) => Some(Label::Assistant),
        None => None,
    };
    let mut query = Query {
        pattern: Pattern::new(&pattern),
        tools: arguments.tools,
        thinking: arguments.thinking,
        role,
        since: arguments.since,
        until: arguments.until,
        before: arguments.before_match,
        after: arguments.after_match,
    };
    if let Some(after) = arguments.after {
        // Every filter but the role holds for the message to start at, so that the replies to a
        // user's message can be shown.
        let start =
            Query { pattern: Pattern::new(&after), role: None, before: 0, after: 0, ..query };
        let Some(time) = start.newest(&sessions, 1).first().and_then(|hit| hit.time) else {
            bail!("no message matches --after '{after}'")
        };
        query.since = Some(time);
        sessions.retain(|session| session.time >= time);
    }

    let color = !arguments.no_color
        && io::stdout().is_terminal()
        && std::env::var_os("NO_COLOR").is_none_or(|value| value.is_empty());
    let marked = query.before + query.after > 0;
    let mut printer =
        Printer::new(&query.pattern, arguments.json, color, arguments.context, marked);
    let print = |hit: Hit| printer.print(&hit).unwrap_or_else(|error| stop(error));
    match arguments.limit.filter(|limit| *limit > 0) {
        Some(limit) => query.newest(&sessions, limit).into_iter().for_each(print),
        None => query.all(&sessions, print),
    }
    let found = printer.finish().unwrap_or_else(|error| stop(error));
    if let Some(hint) = hint.filter(|_| found == 0) {
        eprintln!("{hint}");
    }
    let seconds = started.elapsed().as_secs();
    let could_be_faster = settings.index().is_none() && arguments.file.is_empty() && seconds > 3;
    if could_be_faster && io::stdout().is_terminal() && io::stderr().is_terminal() {
        let command = command();
        eprintln!(
            "tip: that took {seconds} seconds; `{command} --index on` makes searches faster \
             (see --help)"
        );
    }
    Ok(())
}

/// Leaves the sessions that --since, --session, --project and --exclude-project ask for.
fn keep_wanted(sessions: &mut Vec<Session>, arguments: &Arguments) {
    let lowercase = |text: &Option<String>| text.as_deref().unwrap_or_default().to_lowercase();
    let (id, project) = (lowercase(&arguments.session), lowercase(&arguments.project));
    let excluded: Vec<_> =
        arguments.exclude_project.iter().map(|text| text.to_lowercase()).collect();
    sessions.retain(|session| arguments.since.is_none_or(|since| session.time >= since));
    sessions.par_iter_mut().filter(|session| session.stored.is_none()).for_each(|session| {
        // One that cannot be read has no project and id.
        let _ = (session.agent.describe)(session);
    });
    sessions.retain(|session| {
        let name = session.project.to_lowercase();
        name.contains(&project)
            && !excluded.iter().any(|text| name.contains(text))
            && session.id.to_lowercase().starts_with(&id)
    });
}

/// Ends the program when its output cannot be written, quietly if the reader, such as `head`, has
/// read enough.
fn stop(error: io::Error) -> ! {
    if error.kind() != io::ErrorKind::BrokenPipe {
        eprintln!("error: cannot write the results: {error}");
    }
    exit(1)
}
