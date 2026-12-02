//! `infr skill` and `infr skill install [DIR]`: the skill, `skills/infrensic/SKILL.md`, from the
//! binary. The MCP tool `guide` gives the same answer.
//!
//! - **`skill`** answers `{ name, text, lines }`; its text form is `text`, the file byte for
//!   byte, with nothing added.
//! - **`install_skill`** writes `DIR/infrensic/SKILL.md`. DIR is where an agent's tools look for
//!   skills: `~/.claude/skills` when none is given. A file there that holds this skill already
//!   is left as it is; a file that holds other text is kept, with status 3, unless `force`. The
//!   text is written to a new file beside it, then published whole: without `force` by a hard
//!   link, which never replaces a file, so one another writer made after the check is kept,
//!   with status 3; with `force`, renamed over it. Only the temporary this run made is removed.

use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::client::{Client, Exit, Refusal};
use crate::ops::Args;
use crate::out::Text;

/// The skill, as the repository holds it.
pub const SKILL: &str = include_str!("../../../skills/infrensic/SKILL.md");

/// Where an agent's tools look for skills, under HOME, when `install` is given no DIR.
pub const DEFAULT_DIR: &str = ".claude/skills";

/// The skill's own directory and file, under DIR.
const NAME: &str = "infrensic";
const FILE: &str = "SKILL.md";

/// Args: none. Asks no server.
pub fn skill(c: &Client, a: &Args) -> Result<Value, Refusal> {
    let _ = (c, a);
    Ok(json!({ "name": NAME, "text": SKILL, "lines": SKILL.lines().count() }))
}

/// The file, byte for byte.
pub fn skill_text(v: &Value) -> Text {
    Text::out(v["text"].as_str().unwrap_or_default())
}

/// Args: `dir` (else HOME's `.claude/skills`), `force`. Asks no server.
pub fn install_skill(c: &Client, a: &Args) -> Result<Value, Refusal> {
    let force = a.flag("force")?;
    let dir = match a.opt_str("dir")? {
        Some(d) => PathBuf::from(d),
        None => match &c.sources().home {
            Some(home) => home.join(DEFAULT_DIR),
            None => return Err(Refusal::usage(format!("HOME is not set, so there is no ~/{DEFAULT_DIR}: give the directory, as infr skill install DIR"))),
        },
    };
    install_at(&dir.join(NAME).join(FILE), force, &mut || {})
}

/// The install, at `path`. `between` runs after the check and before the file is published:
/// where another writer may come first.
fn install_at(path: &Path, force: bool, between: &mut dyn FnMut()) -> Result<Value, Refusal> {
    let shown = path.display().to_string();
    let answer = |written: bool, replaced: bool| json!({ "path": shown, "written": written, "replaced": replaced, "bytes": SKILL.len(), "lines": SKILL.lines().count() });
    let replaced = match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(Refusal::usage(format!("{shown} is not read: {e}"))),
        Ok(m) if !m.is_file() => return Err(Refusal::usage(format!("{shown} is not a file: nothing is written"))),
        Ok(_) => {
            let held = std::fs::read(path).map_err(|e| Refusal::usage(format!("{shown} is not read: {e}")))?;
            if held == SKILL.as_bytes() {
                return Ok(answer(false, false));
            }
            if !force {
                return Err(Refusal::new(Exit::Stale, format!("{shown} holds other text than this infr's skill, and is kept: compare them with infr skill | diff {shown} -, and give --force to write over it")));
            }
            true
        }
    };
    let not_written = |e: std::io::Error| Refusal::usage(format!("{shown} is not written: {e}"));
    let part = Part::new(path, SKILL.as_bytes()).map_err(not_written)?;
    between();
    match part.publish(path, force, SKILL.as_bytes()) {
        Ok(()) => Ok(answer(true, replaced)),
        // Another writer made the file after the check: what it wrote is kept.
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            if std::fs::read(path).is_ok_and(|held| held == SKILL.as_bytes()) {
                return Ok(answer(false, false));
            }
            Err(Refusal::new(Exit::Stale, format!("{shown} was made by another writer after infr looked, and is kept: compare them with infr skill | diff {shown} -, and give --force to write over it")))
        }
        Err(e) => Err(not_written(e)),
    }
}

/// A temporary file this run made beside the skill's, removed when it is dropped unless it was
/// published. Its name is new to this run: one that is there already is another's, and kept.
struct Part {
    path: PathBuf,
}

impl Part {
    /// `bytes` in a new temporary file in `path`'s directory, made with it, and synced.
    fn new(path: &Path, bytes: &[u8]) -> std::io::Result<Part> {
        static RUNS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let dir = path.parent().expect("the skill's path has a directory");
        std::fs::create_dir_all(dir)?;
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or(0);
        for _ in 0..64 {
            let n = RUNS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let candidate = dir.join(format!(".{FILE}.{}.{nanos:x}.{n}.part", std::process::id()));
            match std::fs::OpenOptions::new().write(true).create_new(true).open(&candidate) {
                Ok(mut f) => {
                    let part = Part { path: candidate };
                    f.write_all(bytes).and_then(|()| f.sync_all())?;
                    return Ok(part);
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "no new name for a temporary file was found beside it"))
    }

    /// The temporary published at `path`. With `replace`, renamed over whatever is there. Without,
    /// never over a file: hard-linked to the name, which fails with `AlreadyExists` when a file
    /// is there, then removed. Where the file system has no hard links, the file is made new at
    /// the name and written, which fails the same way.
    fn publish(self, path: &Path, replace: bool, bytes: &[u8]) -> std::io::Result<()> {
        if replace {
            std::fs::rename(&self.path, path)?;
            std::mem::forget(self);
            return Ok(());
        }
        match std::fs::hard_link(&self.path, path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Err(e),
            Err(_) => {
                let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(path)?;
                f.write_all(bytes).and_then(|()| f.sync_all())
            }
        }
        // The temporary is removed as `self` is dropped.
    }
}

impl Drop for Part {
    fn drop(&mut self) {
        _ = std::fs::remove_file(&self.path);
    }
}

pub fn install_skill_text(v: &Value) -> Text {
    let path = v["path"].as_str().unwrap_or_default();
    let lines = v["lines"].as_u64().unwrap_or_default();
    Text::out(match (v["written"].as_bool(), v["replaced"].as_bool()) {
        (Some(false), _) => format!("{path} holds this skill already: nothing written\n"),
        (_, Some(true)) => format!("wrote the skill over {path}, {lines} lines\n"),
        _ => format!("wrote the skill to {path}, {lines} lines\n"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The names in a directory, sorted.
    fn names(dir: &Path) -> Vec<String> {
        let mut all: Vec<String> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        all.sort();
        all
    }

    #[test]
    fn a_file_made_after_the_check_is_never_replaced_without_force() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("infrensic/SKILL.md");
        let shown = path.display().to_string();
        // Another writer (an editor, another install) makes the file after infr looked.
        let theirs = "---\nname: infrensic\ndescription: a person's own\n---\n";
        let r = install_at(&path, false, &mut || std::fs::write(&path, theirs).unwrap()).unwrap_err();
        assert_eq!(r.exit, Exit::Stale);
        assert_eq!(r.error, format!("{shown} was made by another writer after infr looked, and is kept: compare them with infr skill | diff {shown} -, and give --force to write over it"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), theirs);
        assert_eq!(names(&dir.path().join("infrensic")), vec!["SKILL.md"], "the temporary is removed");
        // One that wrote this same skill first: nothing more to write.
        std::fs::remove_file(&path).unwrap();
        let v = install_at(&path, false, &mut || std::fs::write(&path, SKILL).unwrap()).unwrap();
        assert_eq!((v["written"].clone(), v["replaced"].clone()), (json!(false), json!(false)));
        assert_eq!(names(&dir.path().join("infrensic")), vec!["SKILL.md"]);
        // With --force, the person said to write over whatever is there.
        std::fs::remove_file(&path).unwrap();
        let v = install_at(&path, true, &mut || std::fs::write(&path, theirs).unwrap()).unwrap();
        assert_eq!(v["written"], json!(true));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), SKILL);
        assert_eq!(names(&dir.path().join("infrensic")), vec!["SKILL.md"]);
    }

    #[test]
    fn only_a_temporary_this_run_made_is_removed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("infrensic/SKILL.md");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        // Another run's temporary, named as this run would name its own.
        let other = path.parent().unwrap().join(format!(".{FILE}.{}.part", std::process::id()));
        std::fs::write(&other, "another run's").unwrap();
        install_at(&path, false, &mut || {}).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), SKILL);
        assert_eq!(std::fs::read_to_string(&other).unwrap(), "another run's");
        // A refused install leaves it too.
        std::fs::remove_file(&path).unwrap();
        _ = install_at(&path, false, &mut || std::fs::write(&path, "theirs").unwrap());
        assert_eq!(std::fs::read_to_string(&other).unwrap(), "another run's");
    }
}
