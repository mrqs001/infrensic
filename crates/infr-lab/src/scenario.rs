//! What the lab can inject, and what that injection means.
//!
//! A scenario keeps two things apart. Its causes say what went wrong and where, in the terms a
//! root-cause answer is scored in. Its actions say how the lab made that happen. The actions
//! never reach a predictor.

use std::collections::BTreeSet;
use std::fmt;
use std::path::Path;

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Target {
    #[serde(rename = "otel-demo")]
    OtelDemo,
    #[serde(rename = "systemd-shop")]
    SystemdShop,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CauseType {
    ResourceCpu,
    ResourceMemory,
    ResourceDisk,
    NetworkDelay,
    NetworkLoss,
    NetworkPartition,
    ProcessKilled,
    Unavailable,
    BadDeploy,
    BadConfig,
    CodeFault,
    CapacityCut,
}

/// One thing that went wrong: which entity, and in what way. An entity is a service name such
/// as `checkout`, or `node/<name>` for a fault at host level.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Cause {
    pub entity: String,
    pub cause_type: CauseType,
}

/// How the lab makes a fault happen. Commands are argument lists and never pass through a shell.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum Mechanism {
    /// A Chaos Mesh manifest, as a path to its template.
    ChaosMesh { manifest: String },
    FeatureFlag { flag: String, variant: String },
    Kubectl { apply: Vec<String>, revert: Vec<String> },
    NodeShell { host: String, start: Vec<String>, stop: Vec<String> },
}

impl Mechanism {
    pub fn name(&self) -> &'static str {
        match self {
            Mechanism::ChaosMesh { .. } => "chaos-mesh",
            Mechanism::FeatureFlag { .. } => "feature-flag",
            Mechanism::Kubectl { .. } => "kubectl",
            Mechanism::NodeShell { .. } => "node-shell",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Action {
    pub mechanism: Mechanism,
    pub entity: String,
    /// A command whose output is a fingerprint of the state the action changes. The action took
    /// effect when the fingerprint differs from before, and was undone when it is back.
    pub probe: Vec<String>,
    /// How long the fault may live if the runner dies. Zero for an action that leaves nothing to undo.
    pub expires_s: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Split {
    /// May be looked at while a predictor is developed.
    Dev,
    /// Scored only. Nothing is tuned on these.
    Sealed,
}

fn yes() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Scenario {
    pub id: String,
    pub version: u32,
    pub target: Target,
    pub split: Split,
    #[serde(default)]
    pub causes: Vec<Cause>,
    #[serde(default)]
    pub faults: Vec<Action>,
    /// Changes made at the same time that are not the cause, such as a restart of an unrelated service.
    #[serde(default)]
    pub distractors: Vec<Action>,
    #[serde(default)]
    pub is_control: bool,
    /// False when the scenario deliberately leaves the faulty entity without an observer.
    #[serde(default = "yes")]
    pub observed: bool,
}

#[derive(Debug, PartialEq)]
pub enum ScenarioError {
    Unreadable(String),
    UnknownEntity(String),
    /// A control must inject nothing and blame nothing.
    ControlWithFault(String),
    /// A scenario that is not a control must inject something and name its cause.
    NothingInjected(String),
    /// A fault hits an entity that no cause names.
    FaultWithoutCause(String),
    DuplicateId(String),
    /// A cause names an entity that no fault of the scenario hits.
    CauseWithoutFault(String),
    /// An entity is a cause twice, or has two actions.
    EntityTwice(String),
    /// A control with no observers has nothing to be scored on.
    ControlUnobserved(String),
}

impl fmt::Display for ScenarioError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ScenarioError::Unreadable(why) => write!(f, "{why}"),
            ScenarioError::UnknownEntity(e) => write!(f, "entity {e:?} is not one of the target's entities"),
            ScenarioError::ControlWithFault(id) => write!(f, "{id}: a control has a fault or a cause"),
            ScenarioError::NothingInjected(id) => write!(f, "{id}: not a control, and it has no fault or no cause"),
            ScenarioError::FaultWithoutCause(e) => write!(f, "a fault hits {e:?}, which no cause names"),
            ScenarioError::DuplicateId(id) => write!(f, "two scenarios share the id {id:?}"),
            ScenarioError::CauseWithoutFault(e) => write!(f, "{e:?} is named as a cause and no fault hits it"),
            ScenarioError::EntityTwice(e) => write!(f, "{e:?} is a cause twice, or has two actions"),
            ScenarioError::ControlUnobserved(id) => write!(f, "{id}: a control cannot be unobserved"),
        }
    }
}

impl std::error::Error for ScenarioError {}

/// Every `*.toml` file of a directory, in file-name order.
pub fn load_scenarios(dir: &Path) -> Result<Vec<Scenario>, ScenarioError> {
    let unreadable = |what: &dyn fmt::Display, why: &dyn fmt::Display| ScenarioError::Unreadable(format!("{what}: {why}"));
    let mut paths: Vec<_> = std::fs::read_dir(dir)
        .map_err(|e| unreadable(&dir.display(), &e))?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|x| x == "toml"))
        .collect();
    paths.sort();
    let mut scenarios: Vec<Scenario> = Vec::new();
    for path in paths {
        let text = std::fs::read_to_string(&path).map_err(|e| unreadable(&path.display(), &e))?;
        let scenario: Scenario = toml::from_str(&text).map_err(|e| unreadable(&path.display(), &e))?;
        if scenarios.iter().any(|s| s.id == scenario.id) {
            return Err(ScenarioError::DuplicateId(scenario.id));
        }
        scenarios.push(scenario);
    }
    Ok(scenarios)
}

/// Checks a scenario against the entities its target really has.
pub fn validate(s: &Scenario, known_entities: &BTreeSet<String>) -> Result<(), ScenarioError> {
    let named = s.causes.iter().map(|c| &c.entity).chain(s.faults.iter().map(|a| &a.entity)).chain(s.distractors.iter().map(|a| &a.entity));
    for entity in named {
        if !known_entities.contains(entity) {
            return Err(ScenarioError::UnknownEntity(entity.clone()));
        }
    }
    // One timer guards each acted-on entity, and a cause counts once.
    let mut seen = BTreeSet::new();
    for entity in s.causes.iter().map(|c| &c.entity) {
        if !seen.insert(entity) {
            return Err(ScenarioError::EntityTwice(entity.clone()));
        }
    }
    let mut acted = BTreeSet::new();
    for entity in s.faults.iter().chain(&s.distractors).map(|a| &a.entity) {
        if !acted.insert(entity) {
            return Err(ScenarioError::EntityTwice(entity.clone()));
        }
    }
    if s.is_control {
        if !s.faults.is_empty() || !s.causes.is_empty() {
            return Err(ScenarioError::ControlWithFault(s.id.clone()));
        }
        if !s.observed {
            return Err(ScenarioError::ControlUnobserved(s.id.clone()));
        }
        return Ok(());
    }
    if s.faults.is_empty() || s.causes.is_empty() {
        return Err(ScenarioError::NothingInjected(s.id.clone()));
    }
    for fault in &s.faults {
        if !s.causes.iter().any(|c| c.entity == fault.entity) {
            return Err(ScenarioError::FaultWithoutCause(fault.entity.clone()));
        }
    }
    for cause in &s.causes {
        if !s.faults.iter().any(|a| a.entity == cause.entity) {
            return Err(ScenarioError::CauseWithoutFault(cause.entity.clone()));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn fixture_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/scenarios")
    }

    fn load_one(file: &str) -> Scenario {
        toml::from_str(&std::fs::read_to_string(fixture_dir().join(file)).unwrap()).unwrap()
    }

    fn known(entities: &[&str]) -> BTreeSet<String> {
        entities.iter().map(|e| e.to_string()).collect()
    }

    fn cause(entity: &str, cause_type: CauseType) -> Cause {
        Cause { entity: entity.into(), cause_type }
    }

    fn fault_on(entity: &str) -> Action {
        Action { mechanism: Mechanism::Kubectl { apply: vec!["scale".into()], revert: vec!["scale".into()] }, entity: entity.into(), probe: vec!["true".into()], expires_s: 600 }
    }

    fn scenario_with_cause(entity: &str) -> Scenario {
        Scenario {
            id: "s".into(),
            version: 1,
            target: Target::OtelDemo,
            split: Split::Dev,
            causes: vec![cause(entity, CauseType::Unavailable)],
            faults: vec![fault_on(entity)],
            distractors: vec![],
            is_control: false,
            observed: true,
        }
    }

    #[test]
    fn unknown_entity_is_rejected() {
        let s = scenario_with_cause("chekout");
        assert!(matches!(validate(&s, &known(&["checkout", "cart"])), Err(ScenarioError::UnknownEntity(e)) if e == "chekout"));
    }

    #[test]
    fn unknown_distractor_entity_is_rejected_too() {
        let mut s = scenario_with_cause("cart");
        s.distractors.push(fault_on("adz"));
        assert!(matches!(validate(&s, &known(&["cart", "ad"])), Err(ScenarioError::UnknownEntity(e)) if e == "adz"));
    }

    #[test]
    fn control_with_fault_is_rejected() {
        let mut control = scenario_with_cause("cart");
        control.is_control = true;
        assert_eq!(validate(&control, &known(&["cart"])), Err(ScenarioError::ControlWithFault("s".into())));
        // A control may still carry a distractor: a change that is not a fault.
        let quiet = Scenario { causes: vec![], faults: vec![], distractors: vec![fault_on("cart")], ..control };
        assert_eq!(validate(&quiet, &known(&["cart"])), Ok(()));
    }

    #[test]
    fn a_scenario_that_injects_nothing_and_is_not_a_control_is_rejected() {
        let mut s = scenario_with_cause("cart");
        s.faults.clear();
        assert_eq!(validate(&s, &known(&["cart"])), Err(ScenarioError::NothingInjected("s".into())));
    }

    #[test]
    fn compound_scenario_keeps_a_cause_type_per_entity() {
        let s = load_one("compound.toml");
        assert_eq!(s.causes, vec![cause("cart", CauseType::Unavailable), cause("payment", CauseType::NetworkDelay)]);
        assert_eq!((s.faults.len(), s.distractors.len(), s.split), (2, 1, Split::Sealed));
        assert!(matches!(&s.faults[1].mechanism, Mechanism::ChaosMesh { manifest } if manifest.ends_with("payment-delay.yaml")));
    }

    #[test]
    fn fault_on_an_entity_with_no_cause_is_rejected() {
        let mut s = scenario_with_cause("cart");
        s.faults.push(fault_on("payment"));
        assert_eq!(validate(&s, &known(&["cart", "payment"])), Err(ScenarioError::FaultWithoutCause("payment".into())));
    }

    #[test]
    fn fixture_directory_loads_and_every_fixture_is_valid() {
        let scenarios = load_scenarios(&fixture_dir()).unwrap();
        assert_eq!(scenarios.len(), 4);
        let entities = known(&["cart", "payment", "ad", "node/shop-db"]);
        for s in &scenarios {
            assert_eq!(validate(s, &entities), Ok(()), "{}", s.id);
        }
        let unobserved = scenarios.iter().find(|s| s.id == "db-host-disk-unobserved").unwrap();
        assert!(!unobserved.observed && unobserved.target == Target::SystemdShop);
        assert!(scenarios.iter().find(|s| s.id == "control-quiet").unwrap().is_control);
    }

    #[test]
    fn a_scenario_file_with_an_unknown_cause_type_does_not_load() {
        let text = std::fs::read_to_string(fixture_dir().join("single.toml")).unwrap().replace("unavailable", "gremlins");
        assert!(toml::from_str::<Scenario>(&text).is_err());
    }

    #[test]
    fn a_cause_that_no_fault_delivers_is_rejected() {
        // Naming `back` as a cause without injecting anything there would let an answer of
        // `back` score for a fault that never happened.
        let mut s = scenario_with_cause("mid");
        s.causes.push(cause("back", CauseType::Unavailable));
        assert_eq!(validate(&s, &known(&["mid", "back"])), Err(ScenarioError::CauseWithoutFault("back".into())));
    }

    #[test]
    fn an_entity_named_twice_is_rejected() {
        let mut twice = scenario_with_cause("mid");
        twice.causes.push(cause("mid", CauseType::NetworkDelay));
        assert_eq!(validate(&twice, &known(&["mid"])), Err(ScenarioError::EntityTwice("mid".into())));
        // Two actions on one entity would share one expiry timer.
        let mut both = scenario_with_cause("mid");
        both.distractors.push(fault_on("mid"));
        assert_eq!(validate(&both, &known(&["mid"])), Err(ScenarioError::EntityTwice("mid".into())));
    }

    #[test]
    fn a_control_cannot_be_unobserved() {
        let s = Scenario { causes: vec![], faults: vec![], is_control: true, observed: false, ..scenario_with_cause("mid") };
        assert_eq!(validate(&s, &known(&["mid"])), Err(ScenarioError::ControlUnobserved("s".into())));
    }
}
