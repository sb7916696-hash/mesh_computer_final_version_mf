//! Connects the OpenAI/Ollama gateway to the real cluster.
//!
//! The gateway in [`crate::llm_gateway`] is deliberately ignorant of how a
//! prompt gets answered. This module supplies the answer: it asks the
//! coordinator to run an `llm` task, which is the same task type `mesh llm` and
//! the worker already understand. Nothing here runs inference itself, and
//! nothing here is triggered by a button — a harness sending a request *is* the
//! trigger.
//!
//! Two decisions worth explaining:
//!
//! * The prompt is submitted with `schedule: true`, so the coordinator places it
//!   immediately. A harness waits on the HTTP call, so leaving the task pending
//!   for a maintenance tick would add seconds of dead time to every request.
//! * The wait is bounded. A generation that outlives the budget returns an
//!   error instead of hanging the caller's connection forever; the task keeps
//!   running on the worker and its result is still stored.

use std::sync::Arc;
use std::time::Duration;

use mesh_llm::GatewayModelInfo;
use mesh_types::NodeId;
use serde_json::{json, Value};

use crate::llm_gateway::{ClusterAnswer, ClusterChat};
use crate::state::AppState;
/// How long a gateway request waits for the cluster before reporting failure.
///
/// Longer than a typical generation and shorter than a client's patience. The
/// task itself is not cancelled: its output stays retrievable by id.
const WAIT_BUDGET: Duration = Duration::from_secs(300);

/// Local implementation of [`ClusterChat`] over a coordinator.
pub struct StateCluster {
    state: Arc<AppState>,
    /// Populated by `refresh_models`, read synchronously by the gateway.
    models: Arc<std::sync::RwLock<Vec<GatewayModelInfo>>>,
}

impl StateCluster {
    pub fn new(state: Arc<AppState>) -> Self {
        Self {
            state,
            models: Arc::new(std::sync::RwLock::new(Vec::new())),
        }
    }

    /// The base URL of the coordinator this process knows about.
    fn base(&self) -> String {
        let port = self
            .state
            .http_port
            .load(std::sync::atomic::Ordering::Relaxed);
        format!("http://127.0.0.1:{port}")
    }
}

impl ClusterChat for StateCluster {
    fn list_models(&self) -> Vec<GatewayModelInfo> {
        // Filled by `refresh_models`; an empty list means nothing was found yet.
        self.models.read().map(|m| m.clone()).unwrap_or_default()
    }

    fn refresh_models(
        &self,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Vec<GatewayModelInfo>> + Send>> {
        // The future must outlive this call, so it captures its own handle to the
        // list rather than borrowing `self`.
        let slot = std::sync::Arc::clone(&self.models);
        Box::pin(async move {
            // Only models that were actually discovered are advertised. Listing a
            // model nobody holds would turn a clear "not found" into a worker
            // failure several seconds later.
            let view = crate::llm::view().await;
            let mut models: Vec<GatewayModelInfo> = view
                .models
                .into_iter()
                .map(|m| GatewayModelInfo {
                    id: m.name,
                    size_bytes: m.size_bytes.unwrap_or(0),
                    quantization: m.quantization,
                    digest: None,
                    node_id: NodeId("cluster".into()),
                })
                .collect();
            // Model files on disk are usable too, without any server running.
            for (name, path) in crate::llm::discover_local_gguf_models() {
                if models.iter().any(|m| m.id == name) {
                    continue;
                }
                models.push(GatewayModelInfo {
                    id: name,
                    size_bytes: path.metadata().map(|m| m.len()).unwrap_or(0),
                    quantization: None,
                    digest: None,
                    node_id: NodeId("cluster".into()),
                });
            }
            if let Ok(mut slot) = slot.write() {
                *slot = models.clone();
            }
            models
        })
    }

    fn complete(
        &self,
        model: String,
        prompt: String,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<ClusterAnswer, String>> + Send>,
    > {
        let state = Arc::clone(&self.state);
        let base = self.base();
        Box::pin(async move {
            // Declare the model's footprint so the router can answer the user's
            // actual question: "does this fit here, or must it go to the mesh?"
            // Without this the coordinator has no VRAM requirement to compare and
            // can only ever place the task locally.
            let requirement = model_vram_requirement(&state, &model).await;
            let client = reqwest::Client::new();
            let mut body = json!({
                "name": format!("harness:{}", if model.is_empty() { "auto" } else { &model }),
                "workload_type": "llm",
                "priority": "normal",
                // Loading a model the first time takes minutes on a laptop.
                "timeout_ms": 600_000,
                "payload": {
                    "model": if model.is_empty() { Value::Null } else { json!(model) },
                    "prompt": prompt,
                    "max_tokens": 1024,
                },
                "requirements": requirement,
                "schedule": true,
            });

            // A model file too big for this computer is split with the others.
            let file = crate::llm::discover_local_gguf_models()
                .into_iter()
                .find(|(name, _)| *name == model);
            if let Some((_, path)) = file {
                let size = path.metadata().map(|m| m.len()).unwrap_or(0);
                let nodes: Value = match client.get(format!("{base}/api/v1/nodes")).send().await {
                    Ok(r) => r.json().await.unwrap_or(Value::Null),
                    Err(_) => Value::Null,
                };
                if needs_split(size, &nodes, &state.local_node_id) {
                    body["workload_type"] = json!("distributed_llm");
                    body["payload"]["model_path"] = json!(path.to_string_lossy());
                    // The split shares the memory, so no single device must hold it.
                    body["requirements"] = Value::Null;
                }
            }
            let submitted: Value = client
                .post(format!("{base}/api/v1/tasks"))
                .json(&body)
                .timeout(Duration::from_secs(10))
                .send()
                .await
                .map_err(|e| format!("could not reach the coordinator: {e}"))?
                .json()
                .await
                .map_err(|e| format!("coordinator returned an unreadable reply: {e}"))?;

            let task_id = submitted
                .get("task_id")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    format!(
                        "the coordinator accepted no task: {}",
                        submitted
                            .get("error")
                            .and_then(Value::as_str)
                            .unwrap_or("no reason given")
                    )
                })?
                .to_string();

            let deadline = tokio::time::Instant::now() + WAIT_BUDGET;
            loop {
                if tokio::time::Instant::now() >= deadline {
                    return Err(format!(
                        "the cluster did not finish this prompt within {}s (task {task_id} is still running)",
                        WAIT_BUDGET.as_secs()
                    ));
                }
                tokio::time::sleep(Duration::from_millis(250)).await;

                let task: Value = match client
                    .get(format!("{base}/api/v1/tasks/{task_id}"))
                    .timeout(Duration::from_secs(5))
                    .send()
                    .await
                {
                    Ok(r) => match r.json().await {
                        Ok(v) => v,
                        Err(_) => continue,
                    },
                    // A transient poll failure is not a failed prompt.
                    Err(_) => continue,
                };

                match task.get("state").and_then(Value::as_str).unwrap_or("") {
                    "COMPLETED" => return Ok(read_answer(&task)),
                    "FAILED" | "CANCELLED" => {
                        return Err(task
                            .get("error")
                            .and_then(Value::as_str)
                            .unwrap_or("the worker reported failure without a reason")
                            .to_string())
                    }
                    _ => {}
                }
            }
        })
    }
}

/// Whether a model of `size` bytes does not fit in this computer's free memory
/// while another device is offering to hold part of it.
fn needs_split(size: u64, nodes: &Value, local_node_id: &str) -> bool {
    let Some(nodes) = nodes.as_array() else {
        return false;
    };
    let free = nodes
        .iter()
        .find(|n| n["node_id"] == local_node_id)
        .and_then(|n| n["memory_available_bytes"].as_u64());
    let a_peer_can_help = nodes
        .iter()
        .any(|n| n["node_id"] != local_node_id && n["rpc_endpoint"].is_string());
    // A fifth on top of the file for the context and buffers.
    a_peer_can_help && free.is_some_and(|free| size.saturating_add(size / 5) > free)
}

/// Estimate the memory a model needs, expressed as the coordinator's
/// requirements object.
///
/// This is what lets the router place a large model elsewhere. The number is
/// derived from the model the client asked for: a discovered `.gguf` knows its
/// real size, and a named model falls back to a size parsed from its
/// quantization label or a conservative default. An unknown model deliberately
/// declares nothing, because inventing a requirement would move the task for no
/// reason.
async fn model_vram_requirement(state: &AppState, model: &str) -> Value {
    let wanted = model.trim();
    if wanted.is_empty() || wanted.eq_ignore_ascii_case("auto") {
        return Value::Null;
    }

    // A discovered model has a measured size.
    let view = crate::llm::view().await;
    if let Some(found) = view.models.iter().find(|m| m.name == wanted || m.id == wanted) {
        if let Some(bytes) = found.size_bytes.filter(|b| *b > 0) {
            return json!({
                "vram_bytes": bytes,
                // The same bytes are needed in RAM when the model runs on CPU,
                // so the task is not placed on a device that cannot hold it
                // either way.
                "memory_bytes": bytes,
            });
        }
        if let Some(q) = &found.quantization {
            if let Some(bytes) = estimate_from_quantization(q) {
                return json!({ "vram_bytes": bytes, "memory_bytes": bytes });
            }
        }
    }
    Value::Null
}

/// A rough byte estimate for a quantization label like `Q4_K_M`, `Q8_0`, `F16`.
///
/// Bits per weight are the real determinant of file size; this reads the common
/// labels and returns `None` for anything unrecognised rather than guessing.
fn estimate_from_quantization(label: &str) -> Option<u64> {
    let upper = label.to_ascii_uppercase();
    let bits_per_weight = if upper.contains("Q2") {
        2.6
    } else if upper.contains("Q3") {
        3.5
    } else if upper.contains("Q4") {
        4.8
    } else if upper.contains("Q5") {
        5.6
    } else if upper.contains("Q6") {
        6.6
    } else if upper.contains("Q8") {
        8.5
    } else if upper.contains("F16") || upper.contains("FP16") {
        16.0
    } else if upper.contains("F32") || upper.contains("FP32") {
        32.0
    } else {
        return None;
    };
    // 7B is the reference size the label alone can justify; a model with a real
    // size is handled before this is reached.
    let params = 7_000_000_000f64;
    Some((params * bits_per_weight / 8.0) as u64)
}

/// Pull the generated text out of a completed task record.
///
/// The worker writes `result.response`; older records and the harness path use
/// `output.response`. Both are real shapes, so both are read rather than
/// assuming one and returning an empty string for the other.
fn read_answer(task: &Value) -> ClusterAnswer {    const PATHS: [&str; 4] = [
        "/result/response",
        "/result/output/response",
        "/output/response",
        "/result/output",
    ];
    let mut text = String::new();
    for path in PATHS {
        if let Some(found) = task.pointer(path).and_then(Value::as_str) {
            if !found.trim().is_empty() {
                text = found.to_string();
                break;
            }
        }
    }
    ClusterAnswer {
        text,
        model: task
            .pointer("/result/model")
            .and_then(Value::as_str)
            .unwrap_or("mesh")
            .to_string(),
        node: task
            .get("assigned_node_id")
            .and_then(Value::as_str)
            .map(str::to_string),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quantization_labels_produce_a_plausible_size() {
        // 7B at 4 bits is a bit over 3.5 GiB; at 16 bits, 14 GB.
        let q4 = estimate_from_quantization("Q4_K_M").expect("q4 known");
        let f16 = estimate_from_quantization("F16").expect("f16 known");
        assert!(q4 > 3_000_000_000 && q4 < 5_000_000_000, "q4 = {q4}");
        assert!(f16 > 13_000_000_000 && f16 < 15_000_000_000, "f16 = {f16}");
        assert!(f16 > q4);
    }

    #[test]
    fn an_unrecognised_label_declares_nothing() {
        // Inventing a requirement would move a task for no reason.
        assert_eq!(estimate_from_quantization("mystery-format"), None);
        assert_eq!(estimate_from_quantization(""), None);
    }

    #[test]
    fn reads_the_worker_result_shape() {
        let task = json!({
            "state": "COMPLETED",
            "assigned_node_id": "lab-1",
            "result": { "response": "the answer", "model": "qwen3" }
        });
        let a = read_answer(&task);
        assert_eq!(a.text, "the answer");
        assert_eq!(a.model, "qwen3");
        assert_eq!(a.node.as_deref(), Some("lab-1"));
    }

    #[test]
    fn reads_an_older_nested_shape() {
        let task = json!({
            "result": { "output": { "response": "older answer" } }
        });
        assert_eq!(read_answer(&task).text, "older answer");
    }

    #[test]
    fn an_empty_answer_stays_empty_rather_than_inventing_text() {
        let task = json!({ "state": "COMPLETED", "result": { "response": "  " } });
        assert_eq!(read_answer(&task).text, "");
    }
}

#[cfg(test)]
mod split_tests {
    use super::*;

    #[test]
    fn a_model_is_split_only_when_it_does_not_fit_and_a_peer_can_help() {
        let peers = json!([
            {"node_id": "me", "memory_available_bytes": 1000, "rpc_endpoint": null},
            {"node_id": "peer", "memory_available_bytes": 1000, "rpc_endpoint": "10.0.0.2:50052"},
        ]);
        assert!(needs_split(900, &peers, "me"));
        assert!(!needs_split(500, &peers, "me"));
        let alone = json!([{"node_id": "me", "memory_available_bytes": 1000}]);
        assert!(!needs_split(900, &alone, "me"));
    }
}
