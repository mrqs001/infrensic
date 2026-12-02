use infr_bpf::obi::EVENT_TCP_REQUEST;
use infr_bpf::obi::types::tcp_req;
use infr_model::Role;

use super::{DecodeError, Decoded, endpoints, read_event};

/// Message type bytes of the PostgreSQL wire protocol.
const MSG_SIMPLE_QUERY: u8 = b'Q';
const MSG_ERROR_RESPONSE: u8 = b'E';
/// A message is its type byte and a four-byte length, then the payload.
const MSG_HEADER: usize = 5;
/// `tcp_req.protocol_type` when OBI's kernel side recognised the connection as PostgreSQL.
/// From `enum protocol_type` in `bpf/common/connection_info.h`.
const PROTOCOL_POSTGRES: u8 = 2;
/// The largest message PostgreSQL accepts.
const MAX_MESSAGE_LEN: u32 = 0x3fff_ffff;
/// Words a statement can start with. Anything else is not treated as SQL.
const KEYWORDS: &[&str] = &[
    "SELECT", "INSERT", "UPDATE", "DELETE", "WITH", "BEGIN", "START", "COMMIT", "ROLLBACK", "END", "SAVEPOINT", "RELEASE",
    "CREATE", "ALTER", "DROP", "TRUNCATE", "SET", "RESET", "SHOW", "COPY", "CALL", "DO", "EXPLAIN", "ANALYZE", "VACUUM",
    "PREPARE", "EXECUTE", "DEALLOCATE", "DECLARE", "FETCH", "MOVE", "CLOSE", "LISTEN", "NOTIFY", "UNLISTEN", "LOCK",
    "GRANT", "REVOKE", "VALUES", "TABLE", "MERGE", "REFRESH", "REINDEX", "CLUSTER", "COMMENT", "DISCARD", "CHECKPOINT",
];

/// Decodes a generic TCP request event that carries a PostgreSQL simple query.
///
/// This covers the simple query protocol only: one `Q` message and its response in one event,
/// which is what `psql -c` sends. The extended protocol (Parse, Bind, Execute) spreads a query
/// over several events and needs per-connection state. OBI keeps that state in Go. It is not ported.
pub fn decode_postgres(raw: &[u8]) -> Result<Decoded, DecodeError> {
    let event: tcp_req = read_event(raw, EVENT_TCP_REQUEST)?;
    // Any byte stream can start with 'Q', an encrypted one included. Three things have to agree:
    // the kernel's own protocol tag, a possible message length, and a first word that is SQL.
    // SAFETY: the tag is a one-byte enum, copied out of the event as initialised storage.
    let tag = unsafe { std::mem::transmute_copy::<_, u8>(&event.protocol_type) };
    if tag != PROTOCOL_POSTGRES {
        return Err(DecodeError::Malformed("not tagged as PostgreSQL"));
    }
    if event.buf[0] != MSG_SIMPLE_QUERY {
        return Err(DecodeError::Malformed("not a simple query message"));
    }
    let declared = u32::from_be_bytes([event.buf[1], event.buf[2], event.buf[3], event.buf[4]]);
    if !(5..=MAX_MESSAGE_LEN).contains(&declared) {
        return Err(DecodeError::Malformed("impossible message length"));
    }
    let captured = (event.len as usize).min(event.buf.len());
    let sql = event.buf.get(MSG_HEADER..captured).ok_or(DecodeError::Malformed("query message too short"))?;
    let sql = &sql[..sql.iter().position(|b| *b == 0).unwrap_or(sql.len())];
    let verb: String = skip_blank_and_comments(sql).iter().take_while(|b| b.is_ascii_alphabetic()).map(|b| b.to_ascii_uppercase() as char).collect();
    if !KEYWORDS.contains(&verb.as_str()) {
        return Err(DecodeError::Malformed("query does not start with an SQL keyword"));
    }
    // The generated type keeps the kernel's `bool` as raw storage, because any byte may arrive in it.
    // SAFETY: a `MaybeUninit<bool>` is one initialised byte here, since it was copied out of the event.
    let is_server = unsafe { std::mem::transmute::<std::mem::MaybeUninit<bool>, u8>(event.is_server) } != 0;
    let role = if is_server { Role::Server } else { Role::Client };
    let (local, remote) = endpoints(&event.conn_info, role);
    Ok(Decoded {
        pid: event.pid.host_pid,
        role,
        local,
        remote,
        method: verb,
        target: String::new(),
        status: u16::from(response_has_error(&event.rbuf)),
        start_mono_ns: event.start_monotime_ns,
        duration_ns: event.end_monotime_ns.saturating_sub(event.start_monotime_ns),
    })
}

/// The statement after any leading whitespace and comments. Clients and frameworks often put a
/// comment first, to tag a query with its origin. Block comments nest in PostgreSQL.
/// Empty when a comment is never closed.
fn skip_blank_and_comments(mut sql: &[u8]) -> &[u8] {
    loop {
        let start = sql.iter().position(|b| !b.is_ascii_whitespace()).unwrap_or(sql.len());
        sql = &sql[start..];
        if sql.starts_with(b"--") {
            // PostgreSQL ends a line comment at a line feed or a carriage return.
            let end = sql.iter().position(|b| *b == b'\n' || *b == b'\r').map_or(sql.len(), |i| i + 1);
            sql = &sql[end..];
        } else if sql.starts_with(b"/*") {
            let (mut depth, mut i) = (1usize, 2usize);
            while depth > 0 {
                match sql.get(i..i + 2) {
                    Some(b"/*") => (depth, i) = (depth + 1, i + 2),
                    Some(b"*/") => (depth, i) = (depth - 1, i + 2),
                    Some(_) => i += 1,
                    None => return &[],
                }
            }
            sql = &sql[i..];
        } else {
            return sql;
        }
    }
}

/// Whether the captured start of the response holds an ErrorResponse message. The response is a
/// run of messages, each a type byte and a length, so an error can follow a notice. The walk
/// goes message by message and never looks inside a payload, and stops where the capture ends.
fn response_has_error(captured: &[u8]) -> bool {
    let mut at = 0;
    while let Some(header) = captured.get(at..at + MSG_HEADER) {
        if header[0] == MSG_ERROR_RESPONSE {
            return true;
        }
        let length = u32::from_be_bytes([header[1], header[2], header[3], header[4]]);
        if header[0] == 0 || !(4..=MAX_MESSAGE_LEN).contains(&length) {
            return false; // padding after the response, or not a message at all
        }
        at += 1 + length as usize;
    }
    false
}
