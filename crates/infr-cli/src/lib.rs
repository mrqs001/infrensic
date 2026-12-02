//! `infr`: Infrensic's API from a shell, and as an MCP server.
//!
//! One crate, one binary. Its commands (`main.rs`) and its MCP tools (`mcp.rs`) call the same
//! operations (`ops.rs`); each returns one JSON value, which `--json` prints, the text form is
//! drawn from (`out.rs`), and a tool returns. The server and its token are found, checked and
//! asked in `client.rs`.

pub mod client;
pub mod ops;
pub mod out;

pub mod ask;
pub mod diff;
pub mod discover;
pub mod mcp;
pub mod read;
pub mod skill;
pub mod verify;
pub mod write;
