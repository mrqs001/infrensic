//! `infr` maps each command to an operation in `ops.rs` and prints its result through `out.rs`.
//!
//! A file a command is given (`FILE`, `--query FILE`) is read here, and its text passed on
//! unchanged as `document` or `query`, with its path as `file`.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Args as ClapArgs, Parser, Subcommand};
use infr_cli::client::{Client, Exit, Refusal, Sources};
use infr_cli::ops::{self, Args};
use infr_cli::out;
use serde_json::{Value, json};

/// Infrensic's API from a shell: its projects, what they send, every question the page asks,
/// and their dashboards, read, checked, written and undone.
///
/// The token is read from --token-file, INFR_TOKEN_FILE, INFR_TOKEN, or the config file
/// $XDG_CONFIG_HOME/infrensic/infr.toml (url, and token or token_file), first found first; a
/// file that others can read is refused. The server is --url, INFR_URL, the config file's url,
/// or http://127.0.0.1:7480, on this machine's loopback.
///
/// Exit statuses: 0 done; 1 not taken; 2 usage or configuration; 3 stale or a conflict (read
/// again); 4 refused; 5 not now.
#[derive(Parser)]
#[command(name = "infr", version)]
struct Cli {
    /// Print the answer as JSON: the value an MCP tool returns.
    #[arg(long, global = true)]
    json: bool,
    /// The API's address, http://HOST:PORT on loopback.
    #[arg(long, global = true, value_name = "URL")]
    url: Option<String>,
    /// A file that holds the API's token, readable by you alone.
    #[arg(long, global = true, value_name = "PATH")]
    token_file: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

/// When a question is asked: the hour before the project's newest moment, unless told.
#[derive(ClapArgs)]
struct Times {
    /// How long before the project's newest moment (V): 1h (the default), 30m, 2d.
    #[arg(long, value_name = "LENGTH", conflicts_with_all = ["at", "from", "to", "k"])]
    last: Option<String>,
    /// A held page address, as copied from the page: asked at exactly its V, K and versions.
    #[arg(long, value_name = "ADDRESS", conflicts_with_all = ["from", "to", "k"])]
    at: Option<String>,
    /// The range's start, in nanoseconds since 1970.
    #[arg(long, value_name = "NS", requires = "to")]
    from: Option<u64>,
    /// The range's end, in nanoseconds since 1970; V is the end.
    #[arg(long, value_name = "NS", requires = "from")]
    to: Option<u64>,
    /// The K to ask at; else the server's current one.
    #[arg(long, value_name = "K", requires = "from")]
    k: Option<u64>,
}

impl Times {
    fn pairs(&self) -> Vec<(&'static str, Value)> {
        vec![("last", json!(self.last)), ("at", json!(self.at)), ("from", json!(self.from)), ("to", json!(self.to)), ("k", json!(self.k))]
    }
}

/// The version a change is made from: `--base-version N` (or `--base N`), or `--new` to make it.
#[derive(ClapArgs)]
#[group(required = true, multiple = false)]
struct Base {
    /// The version the change was made from, as read: sent as If-Match: "N".
    #[arg(long = "base-version", visible_alias = "base", value_name = "N")]
    base: Option<u64>,
    /// Make it, where there is none: sent as If-None-Match: *.
    #[arg(long)]
    new: bool,
}

impl Base {
    fn pairs(&self) -> Vec<(&'static str, Value)> {
        vec![("base_version", json!(self.base)), ("new", if self.new { json!(true) } else { Value::Null })]
    }
}

#[derive(Subcommand)]
enum Command {
    /// Check the installed server, collector and host agent. Run on the server with sudo.
    Doctor {
        #[arg(long)]
        project: Option<String>,
        /// Unit running the systemd collector example.
        #[arg(long, default_value = "otelcol-contrib.service")]
        collector_unit: String,
        /// Inspect the local container or pod running the collector example.
        #[arg(long, requires = "project", conflicts_with = "collector_unit")]
        collector_pid: Option<u32>,
    },
    /// List the projects.
    Projects,
    /// What a project sends: each part's metrics, log fields and traces, what is idle, and its
    /// dashboards.
    Discover {
        project: String,
        #[command(flatten)]
        times: Times,
    },
    /// Ask a dashboard query of kind KIND (app-series, log-stats, traces…), its fields as a
    /// panel writes them: FIELD=VALUE, repeated for a list (by=route by=status).
    Ask {
        #[arg(required_unless_present = "query")]
        kind: Option<String>,
        #[arg(value_name = "FIELD=VALUE")]
        fields: Vec<String>,
        #[arg(long)]
        project: String,
        /// One query's JSON, instead of KIND and its fields.
        #[arg(long, value_name = "FILE", conflicts_with_all = ["kind", "fields"])]
        query: Option<PathBuf>,
        /// Print the request made on standard error.
        #[arg(short, long)]
        verbose: bool,
        #[command(flatten)]
        times: Times,
    },
    /// The dashboard schemas in one answer, or a part: panels, queries, or one query kind.
    Schema {
        #[arg(value_name = "panels|queries|KIND")]
        what: Option<String>,
    },
    /// Read, check, write, compare, undo and verify a project's dashboards.
    #[command(subcommand)]
    Dashboard(Dashboard),
    /// Make the project's first dashboard from what it sends; --dry shows what would be made.
    Generate {
        project: String,
        /// Show the generator's dashboard and evidence, and write nothing.
        #[arg(long)]
        dry: bool,
        #[command(flatten)]
        times: Times,
    },
    /// Make or change a project.
    #[command(subcommand)]
    Project(Project),
    /// Make a project's ingest token, written to a new file readable by you alone.
    #[command(subcommand)]
    Token(Token),
    /// Print the Infrensic skill, which teaches an agent to use infr; or install it.
    Skill {
        #[command(subcommand)]
        what: Option<SkillCommand>,
    },
    /// Serve MCP on standard input and output, for an MCP client that starts infr.
    Mcp,
    /// Keep the API's token, read from standard input, in a new config file readable by you
    /// alone, with --url when given. With --token-file, keep its path in the config.
    Login,
}

#[derive(Subcommand)]
enum Dashboard {
    /// A dashboard's text, byte for byte, and its version.
    Get {
        project: String,
        slug: String,
        /// A version kept before; else the current one.
        #[arg(long, value_name = "N")]
        version: Option<u64>,
        /// Write the text to FILE instead of standard output.
        #[arg(short, value_name = "FILE")]
        o: Option<PathBuf>,
    },
    /// The server's check of a dashboard file against the project's current version.
    Check { project: String, file: PathBuf },
    /// Write a dashboard file, made from version N (--base N) or new (--new).
    Put {
        project: String,
        slug: String,
        file: PathBuf,
        #[command(flatten)]
        base: Base,
        /// Why: kept with the version.
        #[arg(long, value_name = "TEXT")]
        note: String,
    },
    /// The changes from the kept version to a file, by JSON pointer.
    Diff { project: String, slug: String, file: PathBuf },
    /// The versions kept, newest first, each with its author and note: a page at a time.
    History {
        project: String,
        slug: String,
        /// How many versions a page holds: 1 to 200, 50 when not given.
        #[arg(long, value_name = "N")]
        limit: Option<u64>,
        /// The versions before version N: the next page, as the last one says.
        #[arg(long, value_name = "N")]
        before: Option<u64>,
    },
    /// Restore version N, as a new version, made from the current version as read.
    Restore {
        project: String,
        slug: String,
        version: u64,
        /// The dashboard's current version, as read: sent as If-Match: "N".
        #[arg(long = "base-version", visible_alias = "base", value_name = "N")]
        base: u64,
    },
    /// Ask every panel's queries as the page does, and say each panel's state.
    Verify {
        project: String,
        slug: String,
        /// The dashboard's version to verify, as a write names it; else the address's, or the current one.
        #[arg(long, value_name = "N")]
        version: Option<u64>,
        /// A variable's value: NAME=VALUE.
        #[arg(long = "var", value_name = "NAME=VALUE")]
        vars: Vec<String>,
        #[command(flatten)]
        times: Times,
    },
}

#[derive(Subcommand)]
enum Project {
    /// Write a project file, made from version N (--base N) or new (--new).
    Put {
        name: String,
        file: PathBuf,
        #[command(flatten)]
        base: Base,
    },
}

#[derive(Subcommand)]
enum Token {
    /// Make an ingest token NAME for a project, written to FILE, created new with mode 600.
    Make {
        project: String,
        name: String,
        #[arg(long, value_name = "FILE")]
        to: PathBuf,
    },
}

#[derive(Subcommand)]
enum SkillCommand {
    /// Write the skill into DIR, as DIR/infrensic/SKILL.md; DIR is ~/.claude/skills when not
    /// given. A different file there is kept, unless --force.
    Install {
        dir: Option<PathBuf>,
        /// Write over a SKILL.md that holds other text.
        #[arg(long)]
        force: bool,
    },
}

/// A file's text, unchanged.
fn text_of(path: &Path) -> Result<String, Refusal> {
    let bytes = std::fs::read(path).map_err(|e| Refusal::usage(format!("{} is not read: {e}", path.display())))?;
    String::from_utf8(bytes).map_err(|_| Refusal::usage(format!("{} is not UTF-8 text: a document is JSON", path.display())))
}

fn path_value(p: &Path) -> Value {
    json!(p.display().to_string())
}

/// The operation a command is, and its arguments.
fn operation(command: Command) -> Result<(&'static str, Args), Refusal> {
    let with = |mut pairs: Vec<(&'static str, Value)>, more: Vec<(&'static str, Value)>| {
        pairs.extend(more);
        Args::of(pairs)
    };
    Ok(match command {
        Command::Projects => ("projects", Args::default()),
        Command::Discover { project, times } => ("discover", with(vec![("project", json!(project))], times.pairs())),
        Command::Ask { kind, fields, project, query, verbose, times } => {
            let query_text = query.as_deref().map(text_of).transpose()?;
            let pairs = vec![
                ("project", json!(project)),
                ("kind", json!(kind)),
                ("fields", if fields.is_empty() { Value::Null } else { json!(fields) }),
                ("query", json!(query_text)),
                ("file", query.as_deref().map(path_value).unwrap_or(Value::Null)),
                ("verbose", if verbose { json!(true) } else { Value::Null }),
            ];
            ("ask", with(pairs, times.pairs()))
        }
        Command::Schema { what } => ("schema", Args::of(vec![("what", json!(what))])),
        Command::Dashboard(d) => match d {
            Dashboard::Get { project, slug, version, o } => ("get_dashboard", Args::of(vec![("project", json!(project)), ("slug", json!(slug)), ("version", json!(version)), ("output", o.as_deref().map(path_value).unwrap_or(Value::Null))])),
            Dashboard::Check { project, file } => ("check_dashboard", Args::of(vec![("project", json!(project)), ("document", json!(text_of(&file)?)), ("file", path_value(&file))])),
            Dashboard::Put { project, slug, file, base, note } => {
                let pairs = vec![("project", json!(project)), ("slug", json!(slug)), ("document", json!(text_of(&file)?)), ("file", path_value(&file)), ("note", json!(note))];
                ("put_dashboard", with(pairs, base.pairs()))
            }
            Dashboard::Diff { project, slug, file } => ("diff_dashboard", Args::of(vec![("project", json!(project)), ("slug", json!(slug)), ("document", json!(text_of(&file)?)), ("file", path_value(&file))])),
            Dashboard::History { project, slug, limit, before } => ("history", Args::of(vec![("project", json!(project)), ("slug", json!(slug)), ("limit", json!(limit)), ("before", json!(before))])),
            Dashboard::Restore { project, slug, version, base } => ("restore_dashboard", Args::of(vec![("project", json!(project)), ("slug", json!(slug)), ("version", json!(version)), ("base_version", json!(base))])),
            Dashboard::Verify { project, slug, version, vars, times } => {
                let pairs = vec![("project", json!(project)), ("slug", json!(slug)), ("version", json!(version)), ("vars", if vars.is_empty() { Value::Null } else { json!(vars) })];
                ("verify_dashboard", with(pairs, times.pairs()))
            }
        },
        Command::Generate { project, dry, times } => (if dry { "generated" } else { "generate" }, with(vec![("project", json!(project))], times.pairs())),
        Command::Project(Project::Put { name, file, base }) => ("put_project", with(vec![("name", json!(name)), ("document", json!(text_of(&file)?)), ("file", path_value(&file))], base.pairs())),
        Command::Token(Token::Make { project, name, to }) => ("make_token", Args::of(vec![("project", json!(project)), ("name", json!(name)), ("to", path_value(&to))])),
        Command::Skill { what: None } => ("skill", Args::default()),
        Command::Skill { what: Some(SkillCommand::Install { dir, force }) } => ("install_skill", Args::of(vec![("dir", dir.as_deref().map(path_value).unwrap_or(Value::Null)), ("force", if force { json!(true) } else { Value::Null })])),
        Command::Login => ("login", Args::default()),
        Command::Doctor { .. } => unreachable!("doctor reads the local installation"),
        Command::Mcp => unreachable!("infr mcp is served, not run as an operation"),
    })
}

/// An argument clap refused. With `--json` anywhere before a `--`, it is a refusal as JSON on
/// standard output, `{ error, status: null, exit: 2 }`, as every other refusal is; without, it is
/// clap's own words on standard error. Either way the status is 2. Help and the version are
/// answers, with status 0.
fn argument_refused(e: clap::Error) -> ExitCode {
    use clap::error::ErrorKind;
    let json = std::env::args_os().skip(1).take_while(|a| a != "--").any(|a| a == "--json");
    if !json || matches!(e.kind(), ErrorKind::DisplayHelp | ErrorKind::DisplayVersion) {
        e.exit();
    }
    let said = e.render().to_string();
    let first = said.lines().next().unwrap_or("").trim();
    let words = first.strip_prefix("error: ").unwrap_or(first);
    refused(None, &Refusal::usage(words), true)
}

fn main() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(e) => return argument_refused(e),
    };
    let json = cli.json;
    if let Command::Doctor { project, collector_unit, collector_pid } = &cli.command {
        let mut check = std::process::Command::new("/usr/bin/python3");
        check.args(["-IB", "/opt/infrensic/current/doctor.py", "--collector-unit", collector_unit]);
        if let Some(name) = project {
            check.arg("--project").arg(name);
        }
        if let Some(pid) = collector_pid {
            check.arg("--collector-pid").arg(pid.to_string());
        }
        if json {
            check.arg("--json");
        }
        if Path::new("/opt/infrensic/current/doctor.py").is_file()
            && let Ok(status) = check.status()
            && let Some(code @ (0 | 1 | 5)) = status.code()
        {
            return ExitCode::from(code as u8);
        }
        return refused(None, &Refusal::not_now("Run doctor on the installed server with its matching release."), json);
    }
    let client = Client::new(Sources::from_process(cli.url, cli.token_file));
    if let Command::Mcp = cli.command {
        return match infr_cli::mcp::serve(&client) {
            Ok(()) => ExitCode::SUCCESS,
            Err(r) => {
                out::refusal_to_stderr(&r);
                ExitCode::from(r.exit.code())
            }
        };
    }
    let (name, args) = match operation(cli.command) {
        Ok(found) => found,
        Err(r) => return refused(None, &r, json),
    };
    let op = ops::find(name).expect("every command is an operation of ops::OPS");
    match (op.run)(&client, &args) {
        Ok(value) => match out::answer(op, &value, json) {
            Ok(()) => ExitCode::from(Exit::Done.code()),
            // The answer was not written whole: status 5, said on standard error.
            Err(lost) => {
                out::refusal_to_stderr(&lost);
                ExitCode::from(lost.exit.code())
            }
        },
        Err(r) => refused(Some(op), &r, json),
    }
}

/// Prints a refusal, and gives its status. When the refusal itself cannot be written, that is
/// said on standard error, and the status is still the refusal's, which is never 0.
fn refused(op: Option<&ops::Op>, r: &Refusal, json: bool) -> ExitCode {
    if let Err(lost) = out::refusal(op, r, json) {
        out::refusal_to_stderr(&lost);
    }
    ExitCode::from(r.exit.code())
}
