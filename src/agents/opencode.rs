//! OpenCode keeps its sessions in a database with `session`, `message` and `part` tables, and Zcode
//! uses the same schema.

use super::{
    Agent, Entry, Part, Session, Visit, data_dir, home, json, open_database, parse, rows, text,
};
use anyhow::Result;

pub static OPENCODE: Agent = Agent {
    name: "opencode",
    label: "OpenCode",
    roots: || vec![data_dir().join("opencode/opencode.db")],
    list: || rows(&OPENCODE, SESSIONS),
    describe: |_| Ok(()),
    read,
};

pub static ZCODE: Agent = Agent {
    name: "zcode",
    label: "Zcode",
    roots: || vec![home().join(".zcode/cli/db/db.sqlite")],
    list: || rows(&ZCODE, SESSIONS),
    describe: |_| Ok(()),
    read,
};

const SESSIONS: &str = "
    SELECT session_id, COUNT(*) || ' ' || MAX(time_updated), MAX(time_updated) * 1000,
    (SELECT directory FROM session WHERE id = session_id)
    FROM part GROUP BY session_id";

fn read(session: &Session, _: Part, visit: Visit) -> Result<u64> {
    let database = open_database(&(session.agent.roots)()[0])?;
    let mut query = database.prepare(
        "SELECT m.data, p.data, p.time_created FROM part p JOIN message m ON m.id = p.message_id
         WHERE p.session_id = ? ORDER BY p.time_created, p.id",
    )?;
    let mut parts = query.query([&session.key])?;
    while let Some(row) = parts.next()? {
        let (Ok(message), Ok(part)) =
            (parse(row.get_ref(0)?.as_bytes()?), parse(row.get_ref(1)?.as_bytes()?))
        else {
            continue;
        };
        let time = row.get::<_, Option<i64>>(2)?.map(|time| time * 1000);
        match (text(&part["type"]), text(&message["role"])) {
            ("text", "user") => visit(Entry::user(time, text(&part["text"]))),
            ("text", "assistant") => visit(Entry::assistant(time, text(&part["text"]))),
            ("reasoning", _) => visit(Entry::thinking(time, text(&part["text"]))),
            ("tool", _) => visit(Entry::call(
                time,
                &part["tool"],
                &part["state"]["input"],
                &json(&part["state"]["output"]),
            )),
            _ => {}
        }
    }
    Ok(0)
}
