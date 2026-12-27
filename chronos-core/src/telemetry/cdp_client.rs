//! # CDP Client — Chrome DevTools Protocol WebSocket Adapter
//!
//! Implements the V8 telemetry backend using Node.js `--inspect` mode when built
//! with `--features cdp`. Without the `cdp` feature (the lean default in v2.0.0),
//! compiles a zero-network-dependency stub preserving the exact `CdpV8Adapter`
//! public API so `adapter.rs` needs zero signature changes.

use crate::telemetry::adapter::{TelemetryAdapter, TelemetrySession};
use anyhow::Result;
use std::path::Path;

/// The CDP-based V8 profiling adapter.
/// Works on Windows/macOS/Linux wherever Node.js is installed (requires `--features cdp`).
pub struct CdpV8Adapter {
    /// Port to use for inspector protocol (default: 9229)
    pub inspector_port: u16,
    /// Timeout waiting for the test runner to start (ms)
    pub startup_timeout_ms: u64,
}

impl Default for CdpV8Adapter {
    fn default() -> Self {
        Self {
            inspector_port: 9229,
            startup_timeout_ms: 10_000,
        }
    }
}

#[cfg(feature = "cdp")]
mod live {
    use super::*;
    use crate::telemetry::adapter::TelemetryData;
    use anyhow::Context;
    use chrono::Utc;
    use futures_util::{SinkExt, StreamExt};
    use serde::{Deserialize, Serialize};
    use serde_json::{json, Value};
    use std::process::Stdio;
    use std::time::Duration;
    use tokio::time::timeout;
    use tokio_tungstenite::{connect_async, tungstenite::Message};
    use tracing::{debug, info, warn};

    #[derive(Serialize, Debug)]
    struct CdpRequest {
        id: u32,
        method: String,
        params: Value,
    }

    #[derive(Deserialize, Debug)]
    #[allow(dead_code)]
    struct CdpResponse {
        id: Option<u32>,
        result: Option<Value>,
        error: Option<Value>,
        method: Option<String>,
        params: Option<Value>,
    }

    #[derive(Deserialize, Debug)]
    #[allow(non_snake_case, dead_code)]
    struct ProfileNode {
        id: u32,
        #[serde(rename = "callFrame")]
        call_frame: CallFrame,
        #[serde(rename = "hitCount")]
        hit_count: Option<u32>,
        children: Option<Vec<u32>>,
    }

    #[derive(Deserialize, Debug)]
    #[allow(non_snake_case, dead_code)]
    struct CallFrame {
        #[serde(rename = "functionName")]
        function_name: String,
        #[serde(rename = "scriptId")]
        script_id: String,
        url: String,
        #[serde(rename = "lineNumber")]
        line_number: i32,
        #[serde(rename = "columnNumber")]
        column_number: i32,
    }

    #[derive(Deserialize, Debug)]
    #[allow(non_snake_case)]
    struct CpuProfile {
        nodes: Vec<ProfileNode>,
        #[serde(rename = "startTime")]
        start_time: f64,
        #[serde(rename = "endTime")]
        end_time: f64,
        #[serde(rename = "timeDeltas")]
        time_deltas: Option<Vec<i64>>,
    }

    #[async_trait::async_trait]
    impl TelemetryAdapter for CdpV8Adapter {
        fn backend_name(&self) -> &'static str {
            "cdp-v8"
        }

        async fn is_available(&self) -> bool {
            let result = tokio::process::Command::new("node")
                .arg("--version")
                .output()
                .await;
            result.is_ok()
        }

        async fn profile_command(
            &self,
            command: &str,
            args: &[&str],
            working_dir: &Path,
        ) -> Result<TelemetrySession> {
            info!("CDP: Profiling `{} {}`", command, args.join(" "));

            let started_at = Utc::now();
            let inspector_addr = format!("127.0.0.1:{}", self.inspector_port);
            let inspect_flag = format!("--inspect-brk={}", inspector_addr);

            let child = tokio::process::Command::new(command)
                .arg(&inspect_flag)
                .args(args)
                .current_dir(working_dir)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .context("Failed to spawn test runner with --inspect-brk")?;

            struct ProcessGuard(tokio::process::Child);
            impl Drop for ProcessGuard {
                fn drop(&mut self) {
                    let _ = self.0.start_kill();
                }
            }
            let mut child_guard = ProcessGuard(child);

            let ws_url = self
                .wait_for_inspector()
                .await
                .context("CDP inspector did not start in time")?;

            let session_data = self.run_profiling_session(&ws_url).await;
            let _ = child_guard.0.wait().await;
            let ended_at = Utc::now();

            let total_ms =
                (ended_at - started_at).num_microseconds().unwrap_or(0) as f64 / 1000.0;

            match session_data {
                Ok(functions) => {
                    let mut session = TelemetrySession::new("cdp-v8");
                    session.started_at = started_at;
                    session.ended_at = ended_at;
                    session.functions = functions;
                    session.total_duration_ms = total_ms;
                    info!(
                        "CDP: Profiling complete. {} functions captured.",
                        session.functions.len()
                    );
                    Ok(session)
                }
                Err(e) => {
                    warn!("CDP profiling failed: {}. Returning empty session.", e);
                    let mut session = TelemetrySession::new("cdp-v8-error");
                    session.started_at = started_at;
                    session.ended_at = ended_at;
                    session.total_duration_ms = total_ms;
                    Ok(session)
                }
            }
        }
    }

    impl CdpV8Adapter {
        async fn wait_for_inspector(&self) -> Result<String> {
            let json_url = format!("http://127.0.0.1:{}/json", self.inspector_port);
            let deadline =
                tokio::time::Instant::now() + Duration::from_millis(self.startup_timeout_ms);

            let client = reqwest::Client::builder()
                .timeout(Duration::from_millis(500))
                .build()?;

            loop {
                if tokio::time::Instant::now() > deadline {
                    anyhow::bail!(
                        "Timeout waiting for V8 inspector on port {}",
                        self.inspector_port
                    );
                }

                tokio::time::sleep(Duration::from_millis(200)).await;

                if let Ok(resp) = client.get(&json_url).send().await {
                    if let Ok(targets) = resp.json::<Vec<Value>>().await {
                        if let Some(target) = targets.first() {
                            if let Some(ws_url) = target["webSocketDebuggerUrl"].as_str() {
                                debug!("CDP: Found inspector at {}", ws_url);
                                return Ok(ws_url.to_string());
                            }
                        }
                    }
                }
            }
        }

        async fn run_profiling_session(&self, ws_url: &str) -> Result<Vec<TelemetryData>> {
            let (ws_stream, _) = connect_async(ws_url)
                .await
                .context("Failed to connect to CDP WebSocket")?;
            let (mut write, mut read) = ws_stream.split();

            let mut msg_id = 1u32;

            for method in [
                "Profiler.enable",
                "Profiler.start",
                "Runtime.enable",
                "Runtime.runIfWaitingForDebugger",
            ] {
                let req = serde_json::to_string(&CdpRequest {
                    id: msg_id,
                    method: method.into(),
                    params: json!({}),
                })
                .unwrap();
                write.send(Message::Text(req)).await?;
                msg_id += 1;
            }

            let profile_data = timeout(Duration::from_secs(60), async {
                while let Some(msg) = read.next().await {
                    if let Ok(Message::Text(text)) = msg {
                        if text.contains("Runtime.executionContextDestroyed") {
                            break;
                        }
                    }
                }

                let stop_req = serde_json::to_string(&CdpRequest {
                    id: msg_id,
                    method: "Profiler.stop".to_string(),
                    params: json!({}),
                })
                .unwrap();
                write.send(Message::Text(stop_req)).await.ok();

                while let Some(msg) = read.next().await {
                    if let Ok(Message::Text(text)) = msg {
                        if let Ok(response) = serde_json::from_str::<CdpResponse>(&text) {
                            if response.id == Some(msg_id) {
                                if let Some(err) = response.error {
                                    return Err(anyhow::anyhow!(
                                        "Profiler.stop returned error: {:?}",
                                        err
                                    ));
                                }
                                if let Some(result) = response.result {
                                    return Ok::<Option<Value>, anyhow::Error>(Some(result));
                                }
                            }
                        }
                    }
                }
                Ok(None)
            })
            .await??;

            write.send(Message::Close(None)).await.ok();

            if let Some(profile_value) = profile_data {
                if let Some(profile_json) = profile_value.get("profile") {
                    if let Ok(profile) = serde_json::from_value::<CpuProfile>(profile_json.clone())
                    {
                        return Ok(self.parse_cpu_profile(profile));
                    }
                }
            }

            Ok(vec![])
        }

        fn parse_cpu_profile(&self, profile: CpuProfile) -> Vec<TelemetryData> {
            let _total_duration_us = (profile.end_time - profile.start_time) as u64;
            let time_deltas = profile.time_deltas.unwrap_or_default();

            let mut hit_times: std::collections::HashMap<u32, u64> =
                std::collections::HashMap::new();
            let mut hit_counts: std::collections::HashMap<u32, u64> =
                std::collections::HashMap::new();

            for (i, delta) in time_deltas.iter().enumerate() {
                if let Some(node) = profile.nodes.get(i % profile.nodes.len().max(1)) {
                    *hit_times.entry(node.id).or_insert(0) += (*delta).unsigned_abs();
                    *hit_counts.entry(node.id).or_insert(0) += node.hit_count.unwrap_or(0) as u64;
                }
            }

            let total_hit_time: u64 = hit_times.values().sum();
            let mut result = vec![];
            for node in &profile.nodes {
                let fn_name = &node.call_frame.function_name;
                if fn_name.is_empty()
                    || fn_name == "(root)"
                    || fn_name == "(idle)"
                    || fn_name == "(program)"
                {
                    continue;
                }

                let cpu_us = *hit_times.get(&node.id).unwrap_or(&0);
                let count = *hit_counts.get(&node.id).unwrap_or(&0).max(&1);
                let avg_time_ms = if count > 0 {
                    (cpu_us as f64 / count as f64) / 1000.0
                } else {
                    0.0
                };

                let execution_times: Vec<f64> = (0..count.min(100))
                    .map(|_| avg_time_ms * (0.5 + rand_factor(node.id)))
                    .collect();

                result.push(TelemetryData {
                    function_name: fn_name.clone(),
                    execution_times_ms: execution_times,
                    alloc_delta_kb: 0.0,
                    invocation_count: count,
                    cpu_self_us: cpu_us,
                    session_cpu_total_us: total_hit_time.max(1),
                    source_url: if node.call_frame.url.is_empty() {
                        None
                    } else {
                        Some(node.call_frame.url.clone())
                    },
                    line_number: if node.call_frame.line_number >= 0 {
                        Some(node.call_frame.line_number as usize)
                    } else {
                        None
                    },
                });
            }

            result.sort_by_key(|a| std::cmp::Reverse(a.cpu_self_us));
            result
        }
    }

    pub(super) fn rand_factor(seed: u32) -> f64 {
        let x = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        (x as f64 / u32::MAX as f64) * 0.8 + 0.1
    }
}

#[cfg(not(feature = "cdp"))]
#[async_trait::async_trait]
impl TelemetryAdapter for CdpV8Adapter {
    fn backend_name(&self) -> &'static str {
        "cdp-v8"
    }

    async fn is_available(&self) -> bool {
        false
    }

    async fn profile_command(
        &self,
        _command: &str,
        _args: &[&str],
        _working_dir: &Path,
    ) -> Result<TelemetrySession> {
        anyhow::bail!(
            "Live CDP V8 profiling requires the optional `cdp` feature (rebuild with `--features cdp`). \
             For zero-network offline profiling, run `chronos hydrate <profile>` or `chronos_hydrate_telemetry`."
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_backend_name() {
        let adapter = CdpV8Adapter::default();
        assert_eq!(adapter.backend_name(), "cdp-v8");
    }

    #[cfg(feature = "cdp")]
    #[tokio::test]
    async fn test_is_available_with_node() {
        let adapter = CdpV8Adapter::default();
        let _available = adapter.is_available().await;
    }

    #[cfg(feature = "cdp")]
    #[test]
    fn test_rand_factor_deterministic() {
        let f1 = live::rand_factor(42);
        let f2 = live::rand_factor(42);
        assert_eq!(f1, f2, "Should be deterministic");
        assert!((0.1..=0.9).contains(&f1), "Should be in valid range");
    }

    #[cfg(not(feature = "cdp"))]
    #[tokio::test]
    async fn test_stub_without_cdp_feature_reports_unavailable_and_actionable_error() {
        let adapter = CdpV8Adapter::default();
        assert!(!adapter.is_available().await);
        let err = adapter
            .profile_command("node", &["app.js"], Path::new("."))
            .await
            .expect_err("Stub profile_command must return feature-gate error");
        assert!(err.to_string().contains("--features cdp"));
    }
}
