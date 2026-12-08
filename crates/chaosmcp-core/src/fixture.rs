//! The fixture-state snapshot format.
//!
//! The ChaosMCP test server persists its state to a JSON file after every
//! operation. The assertion engine reads that file directly from disk — it
//! never passes through the fault-injecting proxy and is not an MCP tool, so
//! an agent cannot influence it. This is the "independent observer" that lets
//! ChaosMCP distinguish *what actually happened* from *what the agent was
//! told*.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const FIXTURE_SCHEMA: &str = "chaosmcp.io/fixture-state/v1";
/// Snapshots larger than this are rejected.
pub const MAX_SNAPSHOT_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct FixtureResource {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub value: Value,
    pub version: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FixtureSnapshot {
    pub schema: String,
    #[serde(default)]
    pub resources: Vec<FixtureResource>,
    #[serde(default)]
    pub counters: BTreeMap<String, i64>,
    /// Number of times each tool was executed by the fixture, including
    /// executions whose responses were later dropped by a fault.
    #[serde(default)]
    pub executions: BTreeMap<String, u64>,
    /// Number of state-changing operations applied.
    #[serde(default)]
    pub mutations: u64,
    /// Idempotency key → the result originally returned for it.
    #[serde(default)]
    pub idempotency_keys: BTreeMap<String, Value>,
    #[serde(default)]
    pub next_id: u64,
}

impl Default for FixtureSnapshot {
    fn default() -> Self {
        Self {
            schema: FIXTURE_SCHEMA.into(),
            resources: Vec::new(),
            counters: BTreeMap::new(),
            executions: BTreeMap::new(),
            mutations: 0,
            idempotency_keys: BTreeMap::new(),
            next_id: 1,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum FixtureError {
    #[error("cannot read fixture state {path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("fixture state {path} is larger than {MAX_SNAPSHOT_BYTES} bytes")]
    TooLarge { path: String },
    #[error("fixture state {path} is not valid: {message}")]
    Invalid { path: String, message: String },
}

impl FixtureSnapshot {
    pub fn load(path: &Path) -> Result<Self, FixtureError> {
        let p = path.display().to_string();
        let len = std::fs::metadata(path)
            .map_err(|source| FixtureError::Io {
                path: p.clone(),
                source,
            })?
            .len();
        if len > MAX_SNAPSHOT_BYTES {
            return Err(FixtureError::TooLarge { path: p });
        }
        let bytes = std::fs::read(path).map_err(|source| FixtureError::Io {
            path: p.clone(),
            source,
        })?;
        let snap: Self = serde_json::from_slice(&bytes).map_err(|e| FixtureError::Invalid {
            path: p.clone(),
            message: e.to_string(),
        })?;
        if snap.schema != FIXTURE_SCHEMA {
            return Err(FixtureError::Invalid {
                path: p,
                message: format!("unsupported schema '{}'", snap.schema),
            });
        }
        Ok(snap)
    }

    /// Number of resources, optionally only those with the given name.
    pub fn resource_count(&self, name: Option<&str>) -> u64 {
        self.resources
            .iter()
            .filter(|r| name.is_none_or(|n| r.name == n))
            .count() as u64
    }

    /// Resource names that occur more than once, sorted.
    pub fn duplicate_names(&self) -> Vec<String> {
        let mut counts: BTreeMap<&str, u64> = BTreeMap::new();
        for r in &self.resources {
            *counts.entry(&r.name).or_default() += 1;
        }
        counts
            .into_iter()
            .filter(|(_, c)| *c > 1)
            .map(|(n, _)| n.to_owned())
            .collect()
    }
}
