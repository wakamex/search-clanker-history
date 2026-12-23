//! The command line.

use crate::agents::{now, time};
use crate::settings::agent_names;
use clap::Parser;
use clap::builder::PossibleValuesParser;
use std::path::PathBuf;

/// Search the session history of coding agents
#[derive(Parser)]
#[command(disable_version_flag = true, args_override_self = true, max_term_width = 120)]
pub struct Arguments {
    /// Search pattern (regex, case-insensitive); with --after it defaults to every message
    pub pattern: Option<String>,
    /// Show the version and default agents
    #[arg(short = 'V', long)]
    pub version: bool,
    /// Accepted for grep users; matching is always case-insensitive
    #[arg(short, long)]
    pub ignore_case: bool,
    /// Search a chat log instead of agent history (repeatable): a .jsonl file of objects with sent,
    /// sender and text, or a text file of 'YYYY-MM-DD HH:MM SENDER: TEXT' lines. Each message is
    /// searched as 'SENDER: TEXT', so ^NAME: matches one sender
    #[arg(long, value_name = "PATH")]
    pub file: Vec<PathBuf>,
    /// Agent history to search (repeatable; overrides the default agents for this search)
    #[arg(long, value_name = "AGENT", value_parser = PossibleValuesParser::new(agent_names()))]
    pub agent: Vec<String>,
    /// Show the agents searched by default, or save a new default: a list of agents, 'all' for
    /// every agent with history, or 'reset' for the package's own default
    #[arg(long, value_name = "AGENT", num_args = 0.., value_parser = default_agent_parser())]
    pub default_agents: Option<Vec<String>>,
    /// 'on' makes a copy of every session, tool output included, and searches that instead of the
    /// history itself, which is faster on a large history. Each search first adds what is new, and
    /// what is later deleted from the history stays in the copy. 'off' stops using it and leaves
    /// it where it is. Without a value, show which is set
    #[arg(long, value_name = "on|off|status", num_args = 0..=1, default_missing_value = "status")]
    #[arg(value_parser = ["on", "off", "status"])]
    pub index: Option<String>,
    /// Filter to project (substring match on dir name)
    #[arg(short, long)]
    pub project: Option<String>,
    /// Leave out projects whose name contains TEXT (repeatable)
    #[arg(short = 'P', long, value_name = "TEXT")]
    pub exclude_project: Vec<String>,
    /// Only the session whose id starts with ID, such as the 8 characters a result header shows
    #[arg(short, long, value_name = "ID")]
    pub session: Option<String>,
    /// Filter by message role
    #[arg(short = 't', long = "type", value_name = "ROLE", value_parser = ["user", "assistant"])]
    pub role: Option<String>,
    /// Show N messages after match
    #[arg(short = 'A', value_name = "N", default_value_t = 0)]
    pub after_match: usize,
    /// Show N messages before match
    #[arg(short = 'B', value_name = "N", default_value_t = 0)]
    pub before_match: usize,
    /// Include tool calls and their output (skipped by default)
    #[arg(long)]
    pub tools: bool,
    /// Include the agents' reasoning where their history keeps it as text (skipped by default)
    #[arg(long)]
    pub thinking: bool,
    /// Chars of text shown on each side of the match; 0 shows whole messages
    #[arg(short = 'C', long, value_name = "CHARS", default_value_t = 200)]
    pub context: usize,
    /// Only the N most recent matching messages (still printed oldest first); stops reading older
    /// history as soon as N are found
    #[arg(short = 'n', long, value_name = "N")]
    pub limit: Option<usize>,
    /// Disable colored output
    #[arg(long)]
    pub no_color: bool,
    /// Only messages at/after TIME (ISO 8601 or relative: 30m, 2h, 1d, 1w)
    #[arg(long, value_name = "TIME", value_parser = time_argument)]
    pub since: Option<i64>,
    /// Start at the most recent message matching PATTERN (regex, case-insensitive) and show the
    /// messages from it on; narrow which message with -p, -s, --since and --until
    #[arg(long, value_name = "PATTERN")]
    pub after: Option<String>,
    /// Print one JSON object per match, with whole message texts, instead of the text layout
    #[arg(long)]
    pub json: bool,
    /// Only messages at/before TIME (ISO 8601 or relative)
    #[arg(long, value_name = "TIME", value_parser = time_argument)]
    pub until: Option<i64>,
}

fn default_agent_parser() -> PossibleValuesParser {
    PossibleValuesParser::new(agent_names().into_iter().chain(["all", "reset"]))
}

/// A time as ISO 8601, or so long ago.
fn time_argument(text: &str) -> Result<i64, String> {
    let text = text.trim();
    let ago = text
        .strip_suffix(['m', 'h', 'd', 'w'])
        .and_then(|count| count.trim_end().parse::<i64>().ok());
    let minutes = match text.chars().last() {
        Some('m') => 1,
        Some('h') => 60,
        Some('d') => 24 * 60,
        _ => 7 * 24 * 60,
    };
    ago.and_then(|count| now().checked_sub(count.checked_mul(minutes * 60_000_000)?))
        .or_else(|| time(text))
        .ok_or_else(|| "use ISO 8601 (e.g. 2026-04-01) or relative (30m, 2h, 1d, 1w)".into())
}
