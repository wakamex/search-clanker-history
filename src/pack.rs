//! Entries as the index has them: those of many sessions compressed together, since much of what
//! agents and tools write is repeated between sessions.

use crate::agents::{Entry, Label, Visit};
use anyhow::{Context, Result};
use std::mem;
use std::ops::Range;
use zstd::bulk::Compressor;

/// About how many bytes of entries a pack has. Larger ones take less space, but more time to read,
/// also because they do not fit in the processor's cache.
pub const SIZE: usize = 2 << 20;
pub const DAMAGED: &str = "the index is damaged; move it away, and --index on makes a new one";

/// The messages and reasoning of some sessions, and apart from them, since most searches leave them
/// out, their tool entries.
#[derive(Default)]
pub struct Pack {
    pub messages: Vec<u8>,
    pub tools: Vec<u8>,
    pub pieces: Vec<Piece>,
}

/// Which part of a pack is a session's.
pub struct Piece {
    pub session: i64,
    pub messages: Range<usize>,
    pub tools: Range<usize>,
}

/// Puts entries into packs. It is meant to be used again, as it keeps the memory it needs for that.
pub struct Packer {
    compressor: Compressor<'static>,
    /// Still being filled, and not compressed yet.
    open: Pack,
    /// How many messages the open piece has after its last tool entry.
    messages: u32,
    full: Vec<Pack>,
}

impl Packer {
    pub fn new() -> Packer {
        let compressor = Compressor::new(6).expect("a valid level");
        Packer { compressor, open: Pack::default(), messages: 0, full: Vec::new() }
    }

    /// Starts a session: the entries added from here on are its.
    pub fn begin(&mut self, session: i64) {
        let (messages, tools) = (self.open.messages.len(), self.open.tools.len());
        let piece = Piece { session, messages: messages..messages, tools: tools..tools };
        self.open.pieces.push(piece);
        self.messages = 0;
    }

    pub fn add(&mut self, entry: &Entry) {
        if self.open.messages.len() + self.open.tools.len() >= SIZE {
            let session = self.open.pieces.last().map_or(0, |piece| piece.session);
            self.close();
            self.begin(session);
        }
        let Pack { messages, tools, pieces } = &mut self.open;
        let bytes = if entry.kind == Label::Tool {
            tools.extend(mem::take(&mut self.messages).to_le_bytes());
            &mut *tools
        } else {
            self.messages += 1;
            &mut *messages
        };
        bytes.extend(entry.time.unwrap_or(i64::MIN).to_le_bytes());
        bytes.extend([entry.kind as u8, entry.role as u8, entry.gone as u8]);
        for text in [&entry.text, &entry.input] {
            bytes.extend((text.len() as u32).to_le_bytes());
            bytes.extend(text.as_bytes());
        }
        if let Some(piece) = pieces.last_mut() {
            (piece.messages.end, piece.tools.end) = (messages.len(), tools.len());
        }
    }

    /// Takes back the entries of the last session, because the rest of them cannot be read.
    pub fn undo(&mut self) {
        let Some(piece) = self.open.pieces.pop() else { return };
        self.open.messages.truncate(piece.messages.start);
        self.open.tools.truncate(piece.tools.start);
        self.full.iter_mut().for_each(|pack| pack.pieces.retain(|it| it.session != piece.session));
    }

    fn close(&mut self) {
        let Pack { messages, tools, pieces } = &mut self.open;
        let mut compress = |bytes: &mut Vec<u8>| {
            let packed = self.compressor.compress(bytes).expect("enough memory");
            bytes.clear();
            packed.as_slice().to_vec() // without the room that was left for more
        };
        let (messages, tools) = (compress(messages), compress(tools));
        self.full.push(Pack { messages, tools, pieces: mem::take(pieces) });
    }

    /// The packs, compressed.
    pub fn finish(&mut self) -> Vec<Pack> {
        self.close();
        let mut packs = mem::take(&mut self.full);
        for pack in &mut packs {
            pack.pieces.retain(|piece| !piece.messages.is_empty() || !piece.tools.is_empty());
        }
        packs.retain(|pack| !pack.pieces.is_empty());
        packs
    }
}

/// Gives the entries of a piece in their order. Each tool entry has in front of it how many
/// messages come first.
pub fn entries(mut messages: &[u8], mut tools: &[u8], visit: Visit) -> Result<()> {
    while !tools.is_empty() {
        for _ in 0..length(&mut tools)? {
            visit(entry(&mut messages)?);
        }
        visit(entry(&mut tools)?);
    }
    while !messages.is_empty() {
        visit(entry(&mut messages)?);
    }
    Ok(())
}

fn entry<'a>(bytes: &mut &'a [u8]) -> Result<Entry<'a>> {
    let time = i64::from_le_bytes(array(bytes)?);
    let [kind, role, gone] = array(bytes)?;
    let label = |number: u8| Label::ALL.get(number as usize).copied().context(DAMAGED);
    let mut text = || {
        let length = length(bytes)?;
        str::from_utf8(bytes.split_off(..length).context(DAMAGED)?).context(DAMAGED)
    };
    let (text, input) = (text()?, text()?);
    let time = (time != i64::MIN).then_some(time);
    let entry = Entry::new(time, label(kind)?, label(role)?, text);
    Ok(Entry { input: input.into(), gone: gone != 0, ..entry })
}

fn length(bytes: &mut &[u8]) -> Result<usize> {
    Ok(u32::from_le_bytes(array(bytes)?) as usize)
}

fn array<const N: usize>(bytes: &mut &[u8]) -> Result<[u8; N]> {
    Ok(bytes.split_off(..N).context(DAMAGED)?.try_into()?)
}
