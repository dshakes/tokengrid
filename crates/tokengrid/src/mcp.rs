//! Lets any agent question the fleet over the Model Context Protocol.
//!
//! Read-only: the views the built-in agents read (the fleet report, replica advice,
//! live latency and what earlier runs changed). Runs on standard input and output, so
//! the client that starts it, a coding agent for instance, decides who may ask.

use std::path::PathBuf;

use rmcp::handler::server::wrapper::Parameters;
use rmcp::{ServerHandler, ServiceExt, tool, tool_handler, tool_router};
use schemars::JsonSchema;
use serde::Deserialize;

use crate::{advise, analyse, curve, journal, prom};

#[derive(Clone)]
pub struct Fleet {
    pub urls: Vec<String>,
    pub ttft: String,
    pub curves: Option<PathBuf>,
    /// The journal file `recent_changes` reads, when the server was given one.
    pub journal: Option<PathBuf>,
}

#[derive(Deserialize, JsonSchema)]
pub struct ReportInput {
    /// Hours of history to read, up to 168.
    hours: f64,
}

#[derive(Deserialize, JsonSchema)]
pub struct AdviceInput {
    /// Hours of history to size on, up to 168.
    hours: f64,
    /// Spare capacity above observed peak, as a fraction from 0 to 1.
    headroom: f64,
}

#[derive(Deserialize, JsonSchema)]
pub struct LatencyInput {
    /// Minutes to look back over, from 1 to 1440.
    minutes: u64,
}

#[derive(Deserialize, JsonSchema)]
pub struct RecentInput {
    /// How many of the latest journal entries to return, from 1 to 50.
    count: usize,
}

fn check(hours: f64) -> Result<f64, String> {
    if hours > 0.0 && hours <= 168.0 {
        Ok(hours)
    } else {
        Err("hours must be above 0 and at most 168".into())
    }
}

#[tool_router]
impl Fleet {
    #[tool(
        description = "Where reserved GPU-hours went over the last `hours`: unallocated, cold model, spare replica, light load or working; tokens within the latency target per GPU-hour by GPU type; and models holding GPUs while serving nothing."
    )]
    async fn fleet_report(&self, Parameters(i): Parameters<ReportInput>) -> Result<String, String> {
        let samples = prom::samples(&self.urls, check(i.hours)?, &self.ttft)
            .await
            .map_err(|e| format!("{e:#}"))?;
        serde_json::to_string(&analyse(&samples, 0.3)).map_err(|e| e.to_string())
    }

    #[tool(
        description = "Proposed replica counts per model and GPU type from observed peak demand and measured capacity curves. A proposal only; nothing is changed. Groups with no curve are reported as unmeasured."
    )]
    async fn replica_advice(
        &self,
        Parameters(i): Parameters<AdviceInput>,
    ) -> Result<String, String> {
        if !(0.0..=1.0).contains(&i.headroom) {
            return Err("headroom must be between 0 and 1".into());
        }
        let samples = prom::samples(&self.urls, check(i.hours)?, &self.ttft)
            .await
            .map_err(|e| format!("{e:#}"))?;
        let curves = match &self.curves {
            Some(dir) => curve::load_dir(dir).map_err(|e| format!("{e:#}"))?,
            None => Vec::new(),
        };
        serde_json::to_string(&advise::advise(&samples, &curves, i.headroom))
            .map_err(|e| e.to_string())
    }

    #[tool(
        description = "Live latency: the share of requests whose first token arrived inside the target over the last `minutes`, fleet-wide. `share_inside_target` is null when there were no requests to judge."
    )]
    async fn latency(&self, Parameters(i): Parameters<LatencyInput>) -> Result<String, String> {
        if !(1..=1440).contains(&i.minutes) {
            return Err("minutes must be from 1 to 1440".into());
        }
        let url = self.urls.first().ok_or("no Prometheus URL")?;
        let base = url.split_once('=').map_or(url.as_str(), |(_, u)| u);
        let share = prom::slo_share(base, &self.ttft, i.minutes * 60)
            .await
            .map_err(|e| format!("{e:#}"))?;
        Ok(
            serde_json::json!({ "target_seconds": self.ttft, "share_inside_target": share })
                .to_string(),
        )
    }

    #[tool(
        description = "What Tokengrid proposed and did lately, newest last: the latest `count` entries of its hash-chained journal, each with the steps, whether each was verified or rolled back, and an agent run's goal and report. Read this before proposing a change that may already have been tried."
    )]
    async fn recent_changes(
        &self,
        Parameters(i): Parameters<RecentInput>,
    ) -> Result<String, String> {
        if !(1..=50).contains(&i.count) {
            return Err("count must be from 1 to 50".into());
        }
        let path = self
            .journal
            .as_deref()
            .ok_or("this server was started without --journal, so it has no record to read")?;
        let lines = journal::recent(path, i.count)
            .await
            .map_err(|e| format!("{e:#}"))?;
        Ok(format!("[{}]", lines.join(",")))
    }
}

#[tool_handler]
impl ServerHandler for Fleet {}

/// Serve until the client closes standard input.
///
/// # Errors
/// When the protocol handshake or the transport fails.
pub async fn serve(fleet: Fleet) -> anyhow::Result<()> {
    fleet
        .serve(rmcp::transport::stdio())
        .await?
        .waiting()
        .await?;
    Ok(())
}
