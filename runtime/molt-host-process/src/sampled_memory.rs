//! Live RSS limits for the ordinary sampled subprocess guard.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io;
use std::time::Duration;

#[cfg(target_os = "macos")]
mod darwin;
#[cfg(target_os = "macos")]
use darwin::host_memory;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux::host_memory;

const GIB: f64 = crate::GIB_BYTES as f64;
const TREE_SLICE: &str = "MOLT_HOST_MEMORY_SLICE_BYTES";
const HARD_PROCESS_GIB: f64 = 112.0 - 0.001;
const HARD_GLOBAL_GIB: f64 = 4096.0 - 0.001;
const DEFAULT_POLL: Duration = Duration::from_millis(100);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RssLimits {
    pub process: u64,
    pub tree: u64,
    pub global: u64,
}

pub struct SampledBudget {
    pub limits: RssLimits,
    pub dynamic_process: bool,
    pub dynamic_tree: bool,
    pub dynamic_global: bool,
    pub dynamic_child: bool,
    pub interactive: bool,
}

#[derive(Clone, Copy, Debug)]
struct Capacity {
    physical: Option<u64>,
    available: Option<u64>,
}

#[derive(Clone, Copy, Debug)]
struct LimitsGiB {
    process: f64,
    tree: f64,
    global: f64,
}

impl LimitsGiB {
    fn to_rss(self) -> io::Result<RssLimits> {
        let limits = [self.process, self.tree, self.global];
        if limits
            .iter()
            .any(|limit| !limit.is_finite() || *limit <= 0.0)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "guard RSS limit must be finite and positive",
            ));
        }
        Ok(RssLimits {
            process: kib_aligned_bytes(self.process),
            tree: kib_aligned_bytes(self.tree),
            global: kib_aligned_bytes(self.global),
        })
    }
}

fn kib_aligned_bytes(gib: f64) -> u64 {
    ((gib * 1024.0 * 1024.0) as u64).saturating_mul(1024)
}

pub struct SampledMemory {
    process: Option<f64>,
    tree: Option<f64>,
    global: Option<f64>,
    child: Option<f64>,
    override_total: Option<f64>,
    override_available: Option<f64>,
    override_reserve: Option<f64>,
    delegated_bytes: Option<u64>,
    initial: RssLimits,
    interactive: bool,
    pub poll_interval: Duration,
    pub keepalive_interval: Option<Duration>,
    pub termination_wait: Duration,
}

fn number(
    environment: &BTreeMap<OsString, OsString>,
    names: [&str; 2],
    predicate: impl Fn(f64) -> bool,
) -> Option<f64> {
    names.into_iter().find_map(|name| {
        environment
            .get(OsStr::new(name))?
            .to_str()?
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|&value| predicate(value))
    })
}

fn seconds(value: Option<f64>, fallback: Duration) -> io::Result<Duration> {
    value.map_or(Ok(fallback), |value| {
        Duration::try_from_secs_f64(value).map_err(io::Error::other)
    })
}

impl SampledMemory {
    /// Resolve the existing CLI guard environment against live host capacity.
    /// The resulting policy never travels in the persistent build record.
    pub fn for_cli(environment: &BTreeMap<OsString, OsString>) -> io::Result<Self> {
        Self::for_cli_at(environment, host_memory())
    }

    fn for_cli_at(
        environment: &BTreeMap<OsString, OsString>,
        capacity: Capacity,
    ) -> io::Result<Self> {
        let any = |_: f64| true;
        let positive = |value: f64| value > 0.0;
        let delegated = environment.get(OsStr::new(TREE_SLICE));
        let delegated_bytes = match delegated {
            Some(raw) if !raw.is_empty() => {
                let value = raw
                    .to_str()
                    .ok_or_else(|| {
                        io::Error::new(
                            io::ErrorKind::InvalidInput,
                            format!("{TREE_SLICE} must be a positive integer"),
                        )
                    })?
                    .trim();
                if value.is_empty() {
                    None
                } else {
                    Some(
                        value
                            .parse::<u64>()
                            .ok()
                            .filter(|&limit| limit > 0)
                            .ok_or_else(|| {
                                io::Error::new(
                                    io::ErrorKind::InvalidInput,
                                    format!("{TREE_SLICE} must be a positive integer"),
                                )
                            })?,
                    )
                }
            }
            _ => None,
        };
        let termination = environment
            .get(OsStr::new("MOLT_MEMORY_GUARD_TERMINATION_WAIT_SEC"))
            .and_then(|raw| raw.to_str())
            .map(str::trim)
            .and_then(|raw| match raw.to_ascii_lowercase().as_str() {
                "false" | "off" | "no" => Some(0.0),
                _ => raw.parse::<f64>().ok().filter(|&value| value >= 0.0),
            });
        let mut policy = Self {
            process: number(
                environment,
                ["MOLT_CLI_MAX_PROCESS_RSS_GB", "MOLT_MAX_PROCESS_RSS_GB"],
                any,
            ),
            tree: number(
                environment,
                ["MOLT_CLI_MAX_TOTAL_RSS_GB", "MOLT_MAX_TOTAL_RSS_GB"],
                any,
            ),
            global: number(
                environment,
                ["MOLT_CLI_MAX_GLOBAL_RSS_GB", "MOLT_MAX_GLOBAL_RSS_GB"],
                any,
            ),
            child: number(
                environment,
                ["MOLT_CLI_CHILD_RLIMIT_GB", "MOLT_CHILD_RLIMIT_GB"],
                any,
            ),
            override_total: number(
                environment,
                ["MOLT_CLI_MEMORY_TOTAL_GB", "MOLT_MEMORY_TOTAL_GB"],
                positive,
            ),
            override_available: number(
                environment,
                ["MOLT_CLI_MEMORY_AVAILABLE_GB", "MOLT_MEMORY_AVAILABLE_GB"],
                positive,
            ),
            override_reserve: number(
                environment,
                ["MOLT_CLI_MEMORY_RESERVE_GB", "MOLT_MEMORY_RESERVE_GB"],
                positive,
            ),
            delegated_bytes,
            interactive: false,
            initial: RssLimits {
                process: 0,
                tree: 0,
                global: 0,
            },
            poll_interval: seconds(
                number(
                    environment,
                    [
                        "MOLT_CLI_MEMORY_GUARD_POLL_SEC",
                        "MOLT_MEMORY_GUARD_POLL_SEC",
                    ],
                    any,
                )
                .filter(|&value| value > 0.0),
                DEFAULT_POLL,
            )?,
            keepalive_interval: match number(
                environment,
                ["MOLT_CLI_KEEPALIVE_SEC", "MOLT_SUBPROCESS_KEEPALIVE_SEC"],
                any,
            ) {
                Some(value) if value <= 0.0 => None,
                value => Some(seconds(value, Duration::from_secs(20))?),
            },
            termination_wait: seconds(termination, Duration::from_secs(2))?,
        };
        if [policy.process, policy.tree, policy.global, policy.child]
            .into_iter()
            .flatten()
            .any(f64::is_nan)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "guard RSS limit is NaN",
            ));
        }
        let adaptive = policy.adaptive(capacity, 0);
        let interactive = environment
            .get(OsStr::new("CODEX_SHELL"))
            .is_some_and(|value| value.to_str().is_some_and(|value| value.trim() == "1"))
            || environment
                .get(OsStr::new("CODEX_INTERNAL_ORIGINATOR_OVERRIDE"))
                .is_some_and(|value| value.to_str().is_some_and(|value| value.contains("Codex")));
        policy.interactive = interactive;
        let dynamic_default = |default: f64, shell_limit: f64| {
            if interactive {
                default.min(shell_limit)
            } else {
                default
            }
        };
        let global = policy
            .global
            .unwrap_or_else(|| dynamic_default(adaptive.global, 36.0))
            .min(HARD_GLOBAL_GIB.min(adaptive.global));
        let tree = policy
            .tree
            .unwrap_or_else(|| dynamic_default(adaptive.tree, 24.0))
            .min(HARD_PROCESS_GIB.min(global));
        let process = policy
            .process
            .unwrap_or_else(|| dynamic_default(adaptive.process, 18.0))
            .min(HARD_PROCESS_GIB.min(tree));
        policy.initial = LimitsGiB {
            process,
            tree,
            global,
        }
        .to_rss()?;
        Ok(policy)
    }

    fn adaptive(&self, capacity: Capacity, accounted_bytes: u64) -> LimitsGiB {
        let physical = self
            .override_total
            .or(capacity.physical.map(|bytes| bytes as f64 / GIB));
        let available = self
            .override_available
            .or(capacity.available.map(|bytes| bytes as f64 / GIB))
            .map(|mut available| {
                available += accounted_bytes as f64 / GIB;
                physical.map_or(available, |physical| available.min(physical))
            });
        let reserve = self
            .override_reserve
            .unwrap_or_else(|| physical.map_or(1.0, |physical| (physical * 0.06).clamp(1.0, 12.0)));
        let delegated = self.delegated_bytes.map(|bytes| bytes as f64 / GIB);
        let usable = if let Some(available) = available {
            let usable = available - reserve;
            if usable > 0.0 {
                usable
            } else {
                (available * 0.50).max(0.25)
            }
        } else if let Some(physical) = physical {
            physical * 0.75
        } else {
            let tree = delegated.map_or(18.0, |limit| limit.min(HARD_PROCESS_GIB));
            return LimitsGiB {
                process: 12.0_f64.min(tree).min((tree * 0.90).max(0.25)),
                tree,
                global: 36.0_f64.max(tree),
            };
        };
        let global = (usable * 0.97).max(0.25);
        let global = physical
            .map_or(global, |physical| {
                global.min((physical - reserve).max(0.25))
            })
            .min(HARD_GLOBAL_GIB);
        let tree = delegated
            .unwrap_or_else(|| (global * 0.60).max(0.25))
            .min(global)
            .min(HARD_PROCESS_GIB);
        let process = (tree * 0.90).max(0.25).min(tree).min(HARD_PROCESS_GIB);
        LimitsGiB {
            process,
            tree,
            global,
        }
    }

    fn limits_at(&self, capacity: Capacity, accounted_bytes: u64) -> io::Result<RssLimits> {
        let adaptive = self.adaptive(capacity, accounted_bytes).to_rss()?;
        Ok(RssLimits {
            process: self
                .process
                .map_or(adaptive.process, |_| self.initial.process),
            tree: self.tree.map_or(adaptive.tree, |_| self.initial.tree),
            global: self.global.map_or(adaptive.global, |_| self.initial.global),
        })
    }

    pub fn current_limits(&self, accounted_bytes: u64) -> io::Result<RssLimits> {
        if self.process.is_some() && self.tree.is_some() && self.global.is_some() {
            return Ok(self.initial);
        }
        self.limits_at(host_memory(), accounted_bytes)
    }

    /// The selected initial envelope and which caps use live observations.
    pub fn admitted_budget(&self) -> SampledBudget {
        SampledBudget {
            limits: self.initial,
            dynamic_process: self.process.is_none(),
            dynamic_tree: self.tree.is_none(),
            dynamic_global: self.global.is_none(),
            dynamic_child: self.child.is_none(),
            interactive: self.interactive,
        }
    }

    pub fn child_backstop(&self) -> io::Result<Option<u64>> {
        if let Some(explicit) = self.child {
            if explicit <= 0.0 {
                return Ok(None);
            }
            if explicit.is_nan() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "invalid child RSS limit",
                ));
            }
            return Ok(Some(kib_aligned_bytes(explicit.min(HARD_GLOBAL_GIB))));
        }
        let limits = self.current_limits(0)?;
        Ok(Some(limits.process.min(limits.tree).min(limits.global)))
    }

    /// Publish the same limits inherited by nested subprocesses today.
    pub fn child_environment(
        &self,
        environment: &mut BTreeMap<OsString, OsString>,
        child: Option<u64>,
    ) {
        let tree = self
            .delegated_bytes
            .map_or(self.initial.tree, |parent| self.initial.tree.min(parent));
        if tree != 0 {
            environment.insert(TREE_SLICE.into(), tree.to_string().into());
        }
        let process = child.map_or(self.initial.process, |child| {
            self.initial.process.min(child)
        });
        let name = OsStr::new("MOLT_BACKEND_MAX_PROCESS_RSS_GB");
        let existing = environment
            .get(name)
            .and_then(|value| value.to_str())
            .and_then(|value| value.trim().parse::<f64>().ok())
            .filter(|&value| value > 0.0);
        let process = process as f64 / GIB;
        let effective = existing.map_or(process, |value| value.min(process));
        environment.insert(name.into(), format!("{effective:.6}").into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limits(process: u64, tree: u64, global: u64) -> RssLimits {
        RssLimits {
            process: process * 1024,
            tree: tree * 1024,
            global: global * 1024,
        }
    }

    #[test]
    fn live_budget_preserves_accounted_memory_and_delegated_slice() {
        let mut environment = BTreeMap::from([
            ("MOLT_MEMORY_TOTAL_GB".into(), "32".into()),
            ("MOLT_MEMORY_AVAILABLE_GB".into(), "12".into()),
        ]);
        let capacity = Capacity {
            physical: None,
            available: None,
        };
        let policy = SampledMemory::for_cli_at(&environment, capacity).unwrap();
        // These budgets are also produced by the current Python tool guard.
        assert_eq!(policy.initial, limits(5_536_380, 6_151_534, 10_252_556));
        assert_eq!(
            policy.limits_at(capacity, crate::GIB_BYTES).unwrap(),
            limits(6_085_624, 6_761_805, 11_269_675)
        );

        environment.extend([
            (TREE_SLICE.into(), "3221225472".into()),
            ("MOLT_CLI_MAX_PROCESS_RSS_GB".into(), "1.75".into()),
            ("MOLT_MAX_PROCESS_RSS_GB".into(), "0.5".into()),
            ("MOLT_CHILD_RLIMIT_GB".into(), "0".into()),
        ]);
        let policy = SampledMemory::for_cli_at(&environment, capacity).unwrap();
        assert_eq!(policy.initial, limits(1_835_008, 3_145_728, 10_252_556));
        assert_eq!(
            policy.limits_at(capacity, crate::GIB_BYTES).unwrap(),
            limits(1_835_008, 3_145_728, 11_269_675)
        );
        assert_eq!(policy.child_backstop().unwrap(), None);
    }
}
