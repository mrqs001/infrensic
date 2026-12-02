//! The source policy: what no case may contain, whatever its scenario.

/// Text that only the lab's own tooling produces.
/// "On client request" is how the service manager acknowledges a kill it was asked for, which
/// in the lab is the injector's.
const MARKERS: [&str; 7] = ["chaos-mesh", "chaos-daemon", "infr-lab-inject", "INFR_LAB_INJECT", "infr-lab-expire-", "tc qdisc", "on client request"];

/// Services left out of every case of every scenario. The demo's flag service logs the name of
/// the flag that was flipped. Dropping it only for flag faults would itself reveal the mechanism.
const DROPPED_ENTITIES: [&str; 2] = ["flagd", "flagd-ui"];

pub(crate) fn is_dropped_entity(entity: &str) -> bool {
    DROPPED_ENTITIES.contains(&entity)
}

/// Whether a row is a trace of the lab's own fault machinery. Such a row would give the answer away.
pub fn is_lab_artifact(namespace: Option<&str>, entity: &str, body: &str) -> bool {
    if namespace == Some("chaos-mesh") {
        return true;
    }
    if MARKERS.iter().any(|marker| entity.contains(marker) || body.contains(marker)) {
        return true;
    }
    // The stress tool is only the lab's when it carries the lab's marker argument.
    body.contains("stress-ng") && body.contains("--infr-lab")
}

/// Whether a journal line is about a login session: the ssh daemon, the login manager, a
/// session's scope, or a user's own service manager. The lab reaches a guest over ssh as root,
/// and it does so where and when it injects a fault, so these lines would point at the answer.
/// A real operator's login is evidence. In the lab the only operator is the injector.
///
/// `field` looks up one of the journal entry's fields by name.
pub fn is_login_session<'a>(field: impl Fn(&str) -> Option<&'a str>, body: &str) -> bool {
    let session_unit = |name: &str| {
        name.starts_with("session-") && name.ends_with(".scope")
            || name.starts_with("user@")
            || name.starts_with("user-runtime-dir@")
            || name.starts_with("user-") && name.ends_with(".slice")
            || name.starts_with("run-user-") && name.ends_with(".mount")
    };
    let is = |name: &str, test: &dyn Fn(&str) -> bool| field(name).is_some_and(test);
    // The unit that wrote the line, the unit a line from the service manager is about, and the writer's slice.
    is("_SYSTEMD_UNIT", &|unit| matches!(unit, "ssh.service" | "sshd.service" | "systemd-logind.service") || session_unit(unit))
        || is("UNIT", &session_unit)
        || is("_SYSTEMD_SLICE", &session_unit)
        // Newer OpenSSH logs as `sshd-session` and `sshd-auth`.
        || is("SYSLOG_IDENTIFIER", &|program| program.starts_with("sshd"))
        // The kernel's login session number of the writer. A daemon has none, which reads as the largest 32-bit number.
        || is("_AUDIT_SESSION", &|session| session != "4294967295")
        // The authentication facilities of syslog, 4 and 10: logins, sessions, sudo.
        || is("SYSLOG_FACILITY", &|facility| matches!(facility, "4" | "10"))
        // Only a user's own service manager writes about user units.
        || field("USER_UNIT").is_some()
        || field("_SYSTEMD_USER_UNIT").is_some()
        // The service manager says which session asked it for something.
        || body.contains("(unit session-")
}
