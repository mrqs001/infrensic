//! Fleet sizes the benchmark runs at.

/// How big the simulated fleet is and how fast it produces data.
#[derive(Clone, Debug, PartialEq)]
pub struct Profile {
    pub name: &'static str,
    pub hosts: u32,
    pub services: u32,
    pub instances_per_host: u32,
    pub series_per_host: u32,
    pub scrape_s: u32,
    /// Log lines stored in full, per host per second: warnings, errors and new templates.
    /// Routine lines are stored as counts and cover 100 lines per host per second.
    pub full_log_lines_per_host_s: f64,
    pub templates: u32,
    pub spans_per_host_s: f64,
    /// Share of instances replaced per hour.
    pub churn_per_hour: f64,
    /// Seconds of history loaded before the live phase.
    pub backfill_s: u64,
}

impl Profile {
    /// A correctness fixture that fits in memory. Its span rate is high so every planted fault
    /// has enough observations to be recovered.
    pub fn tiny() -> Profile {
        Profile {
            name: "tiny",
            hosts: 10,
            services: 5,
            instances_per_host: 4,
            series_per_host: 200,
            scrape_s: 15,
            full_log_lines_per_host_s: 2.0,
            templates: 200,
            spans_per_host_s: 20.0,
            churn_per_hour: 0.05,
            backfill_s: 3_600,
        }
    }

    /// One person's setup: two hosts and a day of history. This and `team` are the sizes the
    /// platform is built for.
    pub fn solo() -> Profile {
        Profile {
            name: "solo",
            hosts: 2,
            services: 6,
            instances_per_host: 12,
            series_per_host: 2_000,
            scrape_s: 15,
            full_log_lines_per_host_s: 10.0,
            templates: 600,
            spans_per_host_s: 40.0,
            churn_per_hour: 0.02,
            backfill_s: 86_400,
        }
    }

    /// A team's setup: thirty hosts and a day of history.
    pub fn team() -> Profile {
        Profile {
            name: "team",
            hosts: 30,
            services: 12,
            instances_per_host: 12,
            series_per_host: 2_000,
            scrape_s: 15,
            full_log_lines_per_host_s: 10.0,
            templates: 2_000,
            spans_per_host_s: 20.0,
            churn_per_hour: 0.05,
            backfill_s: 86_400,
        }
    }

    /// Ten times a team: 24 hours of history, so every query window fits. A check of headroom.
    pub fn small() -> Profile {
        Profile {
            name: "small",
            hosts: 300,
            services: 30,
            instances_per_host: 20,
            series_per_host: 2_000,
            scrape_s: 15,
            full_log_lines_per_host_s: 10.0,
            templates: 3_500,
            spans_per_host_s: 5.0,
            churn_per_hour: 0.05,
            backfill_s: 86_400,
        }
    }

    /// The scale profile: ten times the hosts, with 2 hours of history.
    pub fn medium() -> Profile {
        Profile { name: "medium", hosts: 3_000, services: 120, backfill_s: 7_200, ..Profile::small() }
    }

    pub fn by_name(name: &str) -> Option<Profile> {
        [Profile::tiny(), Profile::solo(), Profile::team(), Profile::small(), Profile::medium()].into_iter().find(|p| p.name == name)
    }
}
