//! The real injector: it runs commands.
//!
//! Every command is bound to this lab. Cluster commands go through `lab/k8s/kc.sh`, which reaches
//! only the lab's own k3s. Node commands go through `lab/vm/ssh.sh`, which reaches only the lab's
//! guests. Node commands carry `INFR_LAB_INJECT=1`, so the scrubber can tell them from the
//! system's own activity.

use std::path::PathBuf;

use tokio::process::Command;

use super::{Injector, RunError};
use crate::scenario::{Action, Mechanism};

pub struct CommandInjector {
    /// The repository root, where `lab/` lives.
    pub root: PathBuf,
}

impl CommandInjector {
    fn kc(&self) -> PathBuf {
        self.root.join("lab/k8s/kc.sh")
    }

    async fn run(&self, program: &std::path::Path, args: &[String]) -> Result<String, RunError> {
        let out = Command::new(program).args(args).output().await.map_err(|e| RunError::Inject(format!("{}: {e}", program.display())))?;
        if !out.status.success() {
            return Err(RunError::Inject(format!("{} {} failed: {}", program.display(), args.join(" "), String::from_utf8_lossy(&out.stderr).trim())));
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    /// Runs a command on a lab guest. Under `INFR_LAB_TEST=1` only, the host `local` is this machine.
    async fn node(&self, host: &str, command: &[String]) -> Result<String, RunError> {
        let Some((program, args)) = command.split_first() else { return Ok(String::new()) };
        if host == "local" {
            if std::env::var("INFR_LAB_TEST").as_deref() != Ok("1") {
                return Err(RunError::Inject("the host `local` is only for the lab's own tests".to_string()));
            }
            return self.run(std::path::Path::new(program), args).await;
        }
        // ssh hands the guest one line of text. Quoting makes the guest's shell split that line
        // back into exactly these arguments, so a command is still an argument list there.
        let argv = vec![host.to_string(), format!("env INFR_LAB_INJECT=1 {}", remote_command(command))];
        self.run(&self.root.join("lab/vm/ssh.sh"), &argv).await
    }

    fn expiry_unit(case_id: &str, action: &Action) -> String {
        format!("infr-lab-expire-{case_id}-{}", action.entity.replace('/', "-"))
    }
}

impl Injector for CommandInjector {
    async fn fingerprint(&self, action: &Action) -> Result<String, RunError> {
        let Some((program, args)) = action.probe.split_first() else { return Err(RunError::Inject(format!("{} has no probe", action.entity))) };
        match (&action.mechanism, program.as_str()) {
            (Mechanism::NodeShell { host, .. }, _) => self.node(host, &action.probe).await,
            // A probe that starts with `kubectl` runs against the lab's cluster and nothing else.
            (_, "kubectl") => self.run(&self.kc(), args).await,
            _ => Err(RunError::Inject(format!("the probe of {} does not start with kubectl", action.entity))),
        }
    }

    async fn start(&self, action: &Action, case_id: &str) -> Result<String, RunError> {
        match &action.mechanism {
            Mechanism::Kubectl { apply, .. } => self.run(&self.kc(), apply).await.map(|_| action.entity.clone()),
            Mechanism::ChaosMesh { manifest } => {
                let path = self.root.join(manifest).to_string_lossy().into_owned();
                self.run(&self.kc(), &["apply".into(), "-f".into(), path]).await.map(|_| action.entity.clone())
            }
            Mechanism::NodeShell { host, start, stop } => {
                // The fault has to end even if this process dies. A timer on the guest runs the
                // stop command when the expiry passes, and a normal stop cancels it.
                if host != "local" && action.expires_s > 0 && !stop.is_empty() {
                    let mut timer = vec!["systemd-run".to_string(), format!("--on-active={}", action.expires_s), format!("--unit={}", Self::expiry_unit(case_id, action))];
                    timer.extend(stop.iter().cloned());
                    self.node(host, &timer).await?;
                }
                self.node(host, start).await.map(|_| host.clone())
            }
            Mechanism::FeatureFlag { flag, .. } => Err(RunError::Inject(format!("the flag {flag} needs the demo target's flag path"))),
        }
    }

    async fn stop(&self, action: &Action, case_id: &str) -> Result<(), RunError> {
        match &action.mechanism {
            Mechanism::Kubectl { revert, .. } if revert.is_empty() => Ok(()),
            Mechanism::Kubectl { revert, .. } => self.run(&self.kc(), revert).await.map(|_| ()),
            Mechanism::ChaosMesh { manifest } => {
                let path = self.root.join(manifest).to_string_lossy().into_owned();
                self.run(&self.kc(), &["delete".into(), "--ignore-not-found".into(), "-f".into(), path]).await.map(|_| ())
            }
            Mechanism::NodeShell { host, stop, .. } => {
                let stopped = self.node(host, stop).await;
                // The timer has to be gone whether or not the stop worked: left armed, it would
                // undo some later run's fault. A timer that already fired is gone too.
                if host != "local" && action.expires_s > 0 {
                    let unit = format!("{}.timer", Self::expiry_unit(case_id, action));
                    let script = format!("systemctl stop {unit} 2>/dev/null; if systemctl is-active -q {unit}; then exit 1; fi");
                    self.node(host, &["sh".to_string(), "-c".to_string(), script]).await?;
                }
                stopped.map(|_| ())
            }
            Mechanism::FeatureFlag { flag, .. } => Err(RunError::Inject(format!("the flag {flag} needs the demo target's flag path"))),
        }
    }
}

/// One line of shell text that a POSIX shell splits back into exactly `command`.
fn remote_command(command: &[String]) -> String {
    // Inside single quotes a shell reads every character as itself. A single quote cannot be
    // inside them, so it closes the quotes, stands escaped on its own, and opens them again.
    command.iter().map(|arg| format!("'{}'", arg.replace('\'', "'\\''"))).collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::remote_command;

    /// What a shell makes of the text: the arguments it would hand to a program, one per line.
    fn argv_seen_by_a_shell(text: &str) -> Vec<String> {
        let out = std::process::Command::new("sh").arg("-c").arg(format!("for a in {text}; do printf '%s\\037' \"$a\"; done")).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap().split('\x1f').filter(|a| !a.is_empty()).map(str::to_string).collect()
    }

    #[test]
    fn a_command_sent_to_a_guest_arrives_as_the_same_arguments() {
        // ssh joins its arguments with spaces and the guest's shell splits them again.
        let command: Vec<String> = ["sh", "-c", "mkdir -p /a b && printf '[Service]\\nRestart=no\\n' > \"$HOME/x\"; echo $(id) `id` *", "it's"].iter().map(|s| s.to_string()).collect();
        assert_eq!(argv_seen_by_a_shell(&remote_command(&command)), command);
    }

    #[test]
    fn an_empty_argument_survives() {
        let command = vec!["printf".to_string(), String::new(), "x".to_string()];
        let text = remote_command(&command);
        assert!(text.contains("''"), "{text}");
    }
}
