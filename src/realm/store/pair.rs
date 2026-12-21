//! Native account stash and character fences share a single gateway transaction.

use std::io::{self, BufRead};

use d2_bnet::mcp_client::char_flags;
use d2_save::d2r::game_version;

use super::{
    BulkReply, LoadedStash, NATIVE_CHARACTER_LENGTH, PairSaveOutcome, SojSale, SojScope, Store,
    character_keys, decimal, invalid_input, invalid_response, read_bulk, read_line,
};

#[cfg(test)]
mod tests;

/// Fixed header length and `ladder_v104.game_version` byte offset in a v104+ native `.d2s` save.
const NATIVE_HEADER_LEN: usize = 403;
const NATIVE_GAME_VERSION_OFFSET: usize = 0xF8;

fn mode(image: &[u8], expected_save_version: u32) -> io::Result<&'static [u8]> {
    if !NATIVE_CHARACTER_LENGTH.contains(&image.len())
        || image.len() < NATIVE_HEADER_LEN
        || image[4..8] != expected_save_version.to_le_bytes()
    {
        return Err(invalid_input("invalid native pair character"));
    }
    let edition = image[NATIVE_GAME_VERSION_OFFSET];
    let status = u16::from(image[0x14]);
    Ok(match (
        edition,
        status & char_flags::HARDCORE != 0,
        status & char_flags::LADDER != 0,
    ) {
        (game_version::CLASSIC, false, false) => b"e1:sc",
        (game_version::CLASSIC, true, false) => b"e1:hc",
        (game_version::CLASSIC, false, true) => b"e1:scl",
        (game_version::CLASSIC, true, true) => b"e1:hcl",
        (game_version::EXPANSION, false, false) => b"e2:sc",
        (game_version::EXPANSION, true, false) => b"e2:hc",
        (game_version::EXPANSION, false, true) => b"e2:scl",
        (game_version::EXPANSION, true, true) => b"e2:hcl",
        (game_version::WARLOCK, false, false) => b"sc",
        (game_version::WARLOCK, true, false) => b"hc",
        (game_version::WARLOCK, false, true) => b"scl",
        (game_version::WARLOCK, true, true) => b"hcl",
        _ => return Err(invalid_input("invalid native pair character")),
    })
}

fn stash_keys(account: &[u8], mode: &[u8]) -> [Vec<u8>; 2] {
    let account = account.to_ascii_lowercase();
    [b"realmd:stashver:".as_slice(), b"realmd:stash:"]
        .map(|prefix| [prefix, &account, b":", mode].concat())
}

impl Store {
    /// Admission supplies the authenticated character. Refuse an intervening replacement,
    /// even one with the same revision, before attaching account data to that character.
    pub(in crate::realm) fn load_pair(
        &mut self,
        account: &[u8],
        character: &[u8],
        revision: u64,
        original: &[u8],
    ) -> io::Result<Option<LoadedStash>> {
        let Some(expected_save_version) = self.native_save_version else {
            return Err(invalid_input("invalid native pair lookup"));
        };
        if revision > i64::MAX as u64 {
            return Err(invalid_input("invalid native pair lookup"));
        }
        let [cv, blob] = character_keys(account, character)?;
        let [sv, stash] = stash_keys(account, mode(original, expected_save_version)?);
        self.command(&[b"D2PAIR.LOAD1", &cv, &blob, &sv, &stash], |reader| {
            read_pair(reader, revision, original)
        })
    }

    /// The optional sale is bound to the same two originals and two new images.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::realm) fn save_pair(
        &mut self,
        account: &[u8],
        character: &[u8],
        revision: u64,
        original: &[u8],
        snapshot: &[u8],
        stash: &LoadedStash,
        updated: &[u8],
        sale: Option<(SojScope, SojSale)>,
    ) -> io::Result<PairSaveOutcome> {
        let Some(expected_save_version) = self.native_save_version else {
            return Err(invalid_input("invalid native pair save"));
        };
        let request = self.save_request(account, character, revision, original, snapshot)?;
        let partition = mode(original, expected_save_version)?;
        let lengths = 1..NATIVE_CHARACTER_LENGTH.end;
        if mode(snapshot, expected_save_version)? != partition
            || stash.version >= i64::MAX as u64
            || !lengths.contains(&updated.len())
            || !(stash.version == 0 && stash.bytes.is_empty()
                || stash.version > 0 && lengths.contains(&stash.bytes.len()))
        {
            return Err(invalid_input("invalid native pair save"));
        }
        let [sv, blob] = stash_keys(account, partition);
        let stamp = stash.version.to_string();
        let mut args: Vec<&[u8]> = vec![
            b"D2PAIR.SAVE1",
            &request.blob_key,
            &request.revision_key,
            &request.character_index,
            b"realmd:dirty",
            &blob,
            &sv,
            request.revision.as_bytes(),
            character,
            &request.dirty_member,
            stamp.as_bytes(),
            snapshot,
            original,
            updated,
            &stash.bytes,
        ];
        let terms;
        if let Some((scope, sale)) = sale {
            let [id, weight, threshold] = sale.args()?;
            terms = [self.soj_key(scope), id, weight, threshold];
            args[0] = b"D2PAIR.SOJ1";
            args.extend(terms.iter().map(String::as_bytes));
        }

        // A dropped reply can follow a commit. Replay the exact request once on a
        // fresh connection so the gateway can verify both successors and any receipt.
        let mut exchange = || {
            self.command(&args, |reader| {
                read_outcome(reader, request.next_revision, stash.version + 1)
            })
        };
        match exchange() {
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::UnexpectedEof
                        | io::ErrorKind::ConnectionReset
                        | io::ErrorKind::ConnectionAborted
                        | io::ErrorKind::BrokenPipe
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::WouldBlock
                ) =>
            {
                exchange()
            }
            result => result,
        }
    }
}

fn bulk(reader: &mut dyn BufRead, max: usize) -> io::Result<Option<Vec<u8>>> {
    match read_bulk(reader, max)? {
        BulkReply::Nil => Ok(None),
        BulkReply::Bytes(value) => Ok(Some(value)),
        BulkReply::Oversized => Err(invalid_response()),
    }
}

fn revision(reader: &mut dyn BufRead) -> io::Result<Option<u64>> {
    let Some(bytes) = bulk(reader, 19)? else {
        return Ok(None);
    };
    let n = decimal(&bytes)?;
    if n > i64::MAX as u64 || matches!(bytes.as_slice(), [b'0', _, ..]) {
        return Err(invalid_response());
    }
    Ok(Some(n))
}

fn read_pair(
    reader: &mut dyn BufRead,
    expected: u64,
    original: &[u8],
) -> io::Result<Option<LoadedStash>> {
    if read_line(reader)? != b"*4" {
        return Err(invalid_response());
    }
    let max = NATIVE_CHARACTER_LENGTH.end - 1;
    let cv = revision(reader)?;
    let character = bulk(reader, max)?;
    let sv = revision(reader)?;
    let stash = bulk(reader, max)?;
    let Some(character) = character else {
        return if cv.is_none() && sv.is_none() && stash.is_none() {
            Ok(None)
        } else {
            Err(invalid_response())
        };
    };
    let stash = match (sv, stash) {
        (None, None) => LoadedStash {
            version: 0,
            bytes: Vec::new(),
        },
        (Some(version), Some(bytes)) if version > 0 && !bytes.is_empty() => {
            LoadedStash { version, bytes }
        }
        _ => return Err(invalid_response()),
    };
    Ok((cv.unwrap_or(0) == expected && character == original).then_some(stash))
}

fn read_outcome(
    reader: &mut dyn BufRead,
    character: u64,
    stash: u64,
) -> io::Result<PairSaveOutcome> {
    // There are only two valid wire images. Match incrementally so EOF in any
    // header or body remains distinguishable from a malformed acknowledgement.
    let (expected, outcome) = match reader.fill_buf()?.first() {
        Some(b'$') => (b"$-1\r\n".to_vec(), PairSaveOutcome::Stale),
        Some(b'*') => (
            super::encode(&[
                character.to_string().as_bytes(),
                stash.to_string().as_bytes(),
            ]),
            PairSaveOutcome::Stored { character, stash },
        ),
        Some(b'-') => {
            read_line(reader)?;
            return Err(invalid_response());
        }
        Some(_) => return Err(invalid_response()),
        None => return Err(io::ErrorKind::UnexpectedEof.into()),
    };
    let mut remaining = expected.as_slice();
    while !remaining.is_empty() {
        let bytes = reader.fill_buf()?;
        if bytes.is_empty() {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let count = bytes.len().min(remaining.len());
        if bytes[..count] != remaining[..count] {
            return Err(invalid_response());
        }
        reader.consume(count);
        remaining = &remaining[count..];
    }
    Ok(outcome)
}
