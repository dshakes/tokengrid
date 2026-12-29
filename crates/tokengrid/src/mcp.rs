//! Lets any agent question the fleet over the Model Context Protocol.
//!
//! Read-only: the same two views the built-in capacity agent reads. Runs on
//! standard input and output, so the client that starts it decides who may ask.

use std::path::PathBuf;

use rmcp::handler::server::wrapper::Parameters;
use rmcp::{ServerHandler, ServiceExt, tool, tool_handler, tool_router};
use schemars::JsonSchema;
use serde::Deserialize;

use crate::{advise, analyse, curve, prom};

#[derive(Clone)]
pub struct Fleet {
    pub urls: Vec<String>,
    pub ttft: String,
    pub curves: Option<PathBuf>,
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
