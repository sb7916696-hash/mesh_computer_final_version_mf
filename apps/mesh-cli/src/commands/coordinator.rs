//! Commands that talk to the room coordinator: pairing codes, node listing and
//! the create/join room aliases.

use clap::Args;
use serde_json::{json, Value};

use crate::agent::{AgentClient, CoordinatorClient};
use crate::commands::GlobalArgs;
use crate::error::{CliError, EXIT_FAILURE, EXIT_OK};
use crate::format::{first, first_text, format_duration, human_bytes, now_ms, text};
use crate::table;

#[derive(Args, Debug)]
pub struct PairingArgs {
    /// Coordinator URL (default: the coordinator the agent is joined to)
    #[arg(long, value_name = "URL")]
    pub coordinator: Option<String>,
}

#[derive(Args, Debug)]
pub struct NodesArgs {
    /// Coordinator URL (default: the coordinator the agent is joined to)
    #[arg(long, value_name = "URL")]
    pub coordinator: Option<String>,
}

#[derive(Args, Debug)]
pub struct CreateRoomArgs {
    /// Room name shown to every device
    #[arg(default_value = "Mesh Room")]
    pub name: String,

    /// SINGLE (administrator only) or MULTIPLE (every device runs work)
    #[arg(long, value_name = "MODE")]
    pub network_mode: Option<String>,

    /// Name shown for this device
    #[arg(long, value_name = "NAME")]
    pub admin_name: Option<String>,

    /// Coordinator URL (default: the coordinator the agent is joined to)
    #[arg(long, value_name = "URL")]
    pub coordinator: Option<String>,
}

#[derive(Args, Debug)]
pub struct JoinRoomArgs {
    /// 6-digit pairing code from `mesh pairing`
    pub code: String,

    /// Name shown for this device
    #[arg(long, value_name = "NAME")]
    pub name: Option<String>,

    /// Coordinator URL (default: the coordinator the agent is joined to)
    #[arg(long, value_name = "URL")]
    pub coordinator: Option<String>,
}

pub async fn pairing(global: &GlobalArgs, args: PairingArgs) -> Result<u8, CliError> {
    let client = coordinator_client(global, args.coordinator.as_deref()).await?;
    let value = client
        .post_json("/api/v1/pairing", &json!({}))
        .await
        .map_err(|error| client.err(error))?;

    let code = first_text(&value, &[&["code"]])
        .filter(|code| !code.is_empty())
        .ok_or_else(|| {
            CliError::new(
                EXIT_FAILURE,
                "the coordinator did not return a pairing code".to_string(),
            )
        })?;

    println!("pairing code: {code}");
    if let Some(remaining) = expiry_text(&value) {
        println!("expires in: {remaining}");
    }
    Ok(EXIT_OK)
}

pub async fn nodes(global: &GlobalArgs, args: NodesArgs) -> Result<u8, CliError> {
    let client = coordinator_client(global, args.coordinator.as_deref()).await?;
    let value = client
        .get_json("/api/v1/nodes")
        .await
        .map_err(|error| client.err(error))?;

    let entries = array_of_nodes(&value);
    if entries.is_empty() {
        println!("no nodes registered yet");
        return Ok(EXIT_OK);
    }

    let rows: Vec<Vec<String>> = entries
        .iter()
        .map(|node| {
            let id = first_text(node, &[&["node_id"], &["id"]]).unwrap_or_else(|| "-".into());
            let name = first_text(node, &[&["display_name"], &["name"]]).unwrap_or_else(|| "-".into());
            let status = first_text(node, &[&["status"]]).unwrap_or_else(|| "-".into());
            let cores = first_text(node, &[&["cpu_cores"], &["capabilities", "cpu", "logical_cores"]])
                .unwrap_or_else(|| "-".into());
            let memory = first(node, &[&["memory_available_bytes"]])
                .and_then(Value::as_u64)
                .map(human_bytes)
                .unwrap_or_else(|| "-".into());
            let runtimes = first(node, &[&["runtimes"], &["capabilities", "runtimes"]])
                .map(runtime_list)
                .unwrap_or_else(|| "-".into());
            vec![id, name, status, cores, memory, runtimes]
        })
        .collect();

    print!(
        "{}",
        table::render(
            &["ID", "NAME", "STATUS", "CORES", "MEM FREE", "RUNTIMES"],
            &rows
        )
    );
    Ok(EXIT_OK)
}

pub async fn create_room(global: &GlobalArgs, args: CreateRoomArgs) -> Result<u8, CliError> {
    let client = coordinator_client(global, args.coordinator.as_deref()).await?;
    let mut body = json!({ "room_name": args.name });
    if let Some(mode) = args.network_mode.as_deref() {
        body["network_mode"] = json!(mode);
    }
    if let Some(admin) = args.admin_name.as_deref() {
        body["admin_name"] = json!(admin);
    }

    let value = client
        .post_json("/api/v1/cluster/create", &body)
        .await
        .map_err(|error| client.err(error))?;

    let room = first_text(&value, &[&["cluster", "room_name"]])
        .unwrap_or_else(|| args.name.clone());
    println!("room created: {room}");
    if let Some(role) = first_text(&value, &[&["role"]]) {
        println!("role: {role}");
    }
    if let Some(node) = first_text(&value, &[&["local_node_id"]]) {
        println!("local node: {node}");
    }
    if let Some(mode) = first_text(&value, &[&["network_mode"]]) {
        println!("network mode: {mode}");
    }
    if let Some(pairing) = first(&value, &[&["pairing_code"]]) {
        if let Some(code) = first_text(pairing, &[&["code"]]) {
            println!("pairing code: {code}");
            if let Some(remaining) = expiry_text(pairing) {
                println!("expires in: {remaining}");
            }
        }
    }
    Ok(EXIT_OK)
}

pub async fn join_room(global: &GlobalArgs, args: JoinRoomArgs) -> Result<u8, CliError> {
    let client = coordinator_client(global, args.coordinator.as_deref()).await?;
    let display_name = args
        .name
        .unwrap_or_else(default_display_name);
    let body = json!({
        "code": args.code,
        "display_name": display_name,
    });

    let value = client
        .post_json("/api/v1/cluster/join", &body)
        .await
        .map_err(|error| client.err(error))?;

    let accepted = value.get("accepted").and_then(Value::as_bool).unwrap_or(true);
    if !accepted {
        let reason = first_text(&value, &[&["reason"], &["error"]])
            .unwrap_or_else(|| "the coordinator rejected the code".to_string());
        return Err(CliError::new(
            EXIT_FAILURE,
            format!("could not join the room: {reason}"),
        ));
    }

    let room = first_text(&value, &[&["cluster", "room_name"]])
        .unwrap_or_else(|| "unknown".to_string());
    println!("joined room: {room}");
    if let Some(role) = first_text(&value, &[&["role"]]) {
        println!("role: {role}");
    }
    if let Some(node) = first_text(&value, &[&["node_id"]]) {
        println!("node: {node}");
    }
    Ok(EXIT_OK)
}

/// Use `--coordinator` when given, otherwise ask the agent which coordinator it
/// is joined to.
async fn coordinator_client(
    global: &GlobalArgs,
    explicit: Option<&str>,
) -> Result<CoordinatorClient, CliError> {
    if let Some(url) = explicit.map(str::trim).filter(|url| !url.is_empty()) {
        return CoordinatorClient::new(url);
    }

    let agent = match AgentClient::connect(global) {
        Ok(agent) => agent,
        Err(_) => return Err(CliError::no_coordinator()),
    };
    let status = match agent.get_json("/v1/status").await {
        Ok(status) => status,
        Err(_) => return Err(CliError::no_coordinator()),
    };
    match first_text(&status, &[&["coordinator"], &["coordinator_url"]])
        .filter(|url| !url.is_empty() && url != "null")
    {
        Some(url) => CoordinatorClient::new(&url),
        None => Err(CliError::no_coordinator()),
    }
}

fn array_of_nodes(value: &Value) -> Vec<Value> {
    if let Some(array) = value.as_array() {
        return array.clone();
    }
    for key in ["nodes", "items"] {
        if let Some(array) = value.get(key).and_then(Value::as_array) {
            return array.clone();
        }
    }
    Vec::new()
}

fn runtime_list(value: &Value) -> String {
    match value {
        Value::Array(items) => {
            let names: Vec<String> = items.iter().map(text).filter(|item| !item.is_empty()).collect();
            if names.is_empty() {
                "-".to_string()
            } else {
                names.join("/")
            }
        }
        other => {
            let rendered = text(other);
            if rendered.is_empty() {
                "-".to_string()
            } else {
                rendered
            }
        }
    }
}

/// `expires in` text from `expires_at_ms`, or a directly reported expiry.
fn expiry_text(value: &Value) -> Option<String> {
    if let Some(expires_at) = first(value, &[&["expires_at_ms"], &["expiry_ms"]])
        .and_then(Value::as_i64)
    {
        let remaining = expires_at.saturating_sub(now_ms());
        if remaining <= 0 {
            return Some("expired".to_string());
        }
        return Some(format_duration(remaining));
    }
    first_text(value, &[&["expiry"], &["expires_at"]])
        .filter(|raw| !raw.is_empty())
        .map(|raw| format!("at {raw}"))
}

fn default_display_name() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "mesh-cli".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc3339_expiry_is_printed_verbatim() {
        let text = expiry_text(&json!({"expiry": "2026-01-01T00:00:00Z"}))
            .expect("expiry present");
        assert_eq!(text, "at 2026-01-01T00:00:00Z");
    }

    #[test]
    fn epoch_expiry_becomes_a_countdown_or_expired() {
        let soon = expiry_text(&json!({"expires_at_ms": now_ms() + 252_000})).expect("expiry");
        assert!(soon.contains('m'), "expected minutes, got {soon}");
        assert_eq!(
            expiry_text(&json!({"expires_at_ms": 1})).as_deref(),
            Some("expired")
        );
        assert!(expiry_text(&json!({})).is_none());
    }

    #[test]
    fn node_payloads_accept_array_and_wrapper_shapes() {
        assert_eq!(array_of_nodes(&json!([{"node_id": "a"}])).len(), 1);
        assert_eq!(array_of_nodes(&json!({"nodes": [{}, {}]})).len(), 2);
        assert!(array_of_nodes(&json!({"other": 1})).is_empty());
    }

    #[test]
    fn runtimes_render_as_a_slash_list() {
        assert_eq!(runtime_list(&json!(["native", "python"])), "native/python");
        assert_eq!(runtime_list(&json!([])), "-");
        assert_eq!(runtime_list(&json!(null)), "-");
    }
}
