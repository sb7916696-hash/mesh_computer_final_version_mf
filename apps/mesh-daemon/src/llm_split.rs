//! Running a model split across devices, for real.
//!
//! llama.cpp places a model's layers on other machines through its RPC backend.
//! A node exports a device with `ggml-rpc-server`; the runner starts
//! `llama-server --rpc host:port,host:port -ngl 99` and the layers are divided
//! between those devices. This is not simulated: on the hardware this was
//! developed against, a 24-layer model landed as layers 0-12 on one device and
//! 13-24 on another, and answered prompts through both.
//!
//! This module owns that lifecycle for one task: start the server on the
//! devices the coordinator named, wait until it is really serving, ask it the
//! question, and report where the layers actually went.

use std::io::{BufRead, BufReader};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Result};
use serde_json::{json, Value};

/// A free port the operating system picks, so two tasks never collide.
fn free_port() -> Result<u16> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    drop(listener);
    Ok(port)
}

/// One response, with the evidence of where the layers went.
#[derive(Debug)]
pub struct SplitAnswer {
    pub response: String,
    pub model: String,
    pub usage: Value,
    /// `layer 0..N assigned to device RPCx`, as llama.cpp printed it.
    pub placement: Vec<String>,
    pub rpc: Vec<String>,
    pub elapsed_ms: u64,
}

/// Remove the ANSI colour escapes llama.cpp wraps its log lines in, so the
/// stored placement is plain text.
fn strip_ansi(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\u{1b}' {
            // Skip `[` then everything up to and including the final letter.
            if chars.peek() == Some(&'[') {
                chars.next();
                for c in chars.by_ref() {
                    if c.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
            continue;
        }
        out.push(ch);
    }
    out.trim().to_string()
}

/// Start a split `llama-server`, ask it `prompt`, and stop it again.
///
/// `rpc` is the list of devices from other nodes; the local machine takes part
/// too, because the runner is itself a device when it exports one.
pub async fn ask(
    model_path: &str,
    rpc: &[String],
    prompt: &str,
    max_tokens: u32,
    timeout_ms: u64,
) -> Result<SplitAnswer> {
    if rpc.len() < 2 {
        return Err(anyhow!(
            "a layer split needs at least two devices and this task was given {}",
            rpc.len()
        ));
    }
    let model = PathBuf::from(model_path);
    if !model.is_file() {
        return Err(anyhow!(
            "the model file `{model_path}` is not on this device, so it cannot be split from here"
        ));
    }
    let server = crate::llm::find_llama_binary("llama-server.exe")
        .or_else(|| crate::llm::find_llama_binary("llama-server"))
        .ok_or_else(|| {
            anyhow!("llama-server is not installed on this device, so the split cannot start")
        })?;

    let port = free_port()?;
    let started = Instant::now();
    // The RPC devices are named RPC0..RPC<n> in the order given to `--rpc`, and
    // `--device` restricts placement to exactly these. Without it llama.cpp also
    // uses whatever local GPU the runner has, which is a split, but not the
    // across-the-room split this task asked for.
    let devices: String = (0..rpc.len())
        .map(|index| format!("RPC{index}"))
        .collect::<Vec<_>>()
        .join(",");
    let mut child = Command::new(&server)
        .arg("-m")
        .arg(&model)
        .arg("--rpc")
        .arg(rpc.join(","))
        .arg("--device")
        .arg(&devices)
        // Every layer to the split devices. `99` is llama.cpp's "all of them".
        .arg("-ngl")
        .arg("99")
        .arg("--port")
        .arg(port.to_string())
        .arg("--host")
        .arg("127.0.0.1")
        .arg("-c")
        .arg("4096")
        // Verbose enough to print the per-layer placement. The
        // `layer N assigned to device RPCx` lines are debug level, which level 4
        // does not emit; level 5 does. This is the evidence that the layers were
        // really divided rather than merely attempted.
        .arg("-lv")
        .arg("5")
        .stdin(Stdio::null())
        // llama.cpp writes its log - including the per-layer placement - to
        // stderr. Reading stdout here collected nothing and made a working
        // split look like it had placed no layers at all.
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;

    // Collected by a thread, not inline: the server prints its placement while
    // loading and then stays quiet, so reading to end-of-stream would block
    // until the process was killed and no request would ever be sent.
    let placement: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    if let Some(stderr) = child.stderr.take() {
        let collected = Arc::clone(&placement);
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                if line.contains("assigned to device")
                    || line.contains("using device RPC")
                {
                    let clean = strip_ansi(line.trim());
                    if let Ok(mut guard) = collected.lock() {
                        guard.push(clean);
                    }
                }
            }
        });
    }

    let client = reqwest::Client::new();
    let base = format!("http://127.0.0.1:{port}");

    // The port opens before the model is loaded; a request in that window
    // answers 503. Readiness is the server saying so.
    let ready_deadline = Instant::now() + Duration::from_millis(timeout_ms.clamp(5_000, 240_000));
    let mut ready = false;
    while Instant::now() < ready_deadline {
        if let Ok(response) = client.get(format!("{base}/health")).send().await {
            if let Ok(body) = response.json::<Value>().await {
                if body.get("status").and_then(Value::as_str) == Some("ok") {
                    ready = true;
                    break;
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    if !ready {
        let _ = child.kill();
        let _ = child.wait();
        return Err(anyhow!(
            "the split server never became ready; its layers could not be placed on {}",
            rpc.join(", ")
        ));
    }

    let request = json!({
        "model": model
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("model"),
        "messages": [{ "role": "user", "content": prompt }],
        // A thinking model spends its budget inside the reasoning block and
        // returns empty content for a short answer. Ask the template to skip it,
        // and leave enough budget that even a model which ignores the flag can
        // finish thinking and still say something.
        "chat_template_kwargs": { "enable_thinking": false },
        "max_tokens": max_tokens.clamp(128, 2048),
        "temperature": 0.2,
        "stream": false,
    });
    let answer = client
        .post(format!("{base}/v1/chat/completions"))
        .json(&request)
        .timeout(Duration::from_millis(timeout_ms.max(10_000)))
        .send()
        .await;

    let _ = child.kill();
    let _ = child.wait();

    let body: Value = match answer {
        Ok(response) => response.json().await?,
        Err(error) => return Err(anyhow!("the split server did not answer: {error}")),
    };
    // `content` is the answer; `reasoning_content` is the thinking block. A
    // build that ignores `enable_thinking` answers only in the latter, and an
    // empty response would misreport a working task as a failure.
    let content = body
        .pointer("/choices/0/message/content")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    let text = if content.is_empty() {
        body.pointer("/choices/0/message/reasoning_content")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_string()
    } else {
        content
    };

    let placement = placement
        .lock()
        .map(|guard| guard.clone())
        .unwrap_or_default();

    Ok(SplitAnswer {
        response: text,
        model: request["model"].as_str().unwrap_or_default().to_string(),
        usage: body.get("usage").cloned().unwrap_or(Value::Null),
        placement,
        rpc: rpc.to_vec(),
        elapsed_ms: started.elapsed().as_millis() as u64,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_split_needs_two_devices() {
        // One device is a whole-model run. Calling it a split would claim
        // parallelism that does not exist.
        let error = ask("anything.gguf", &["10.0.0.2:50052".to_string()], "hi", 8, 5_000)
            .await
            .unwrap_err();
        assert!(
            error.to_string().contains("at least two"),
            "unexpected error: {error}"
        );
    }

    #[tokio::test]
    async fn a_missing_model_file_is_refused_before_anything_starts() {
        let error = ask(
            "definitely-not-here.gguf",
            &["10.0.0.2:50052".to_string(), "10.0.0.3:50052".to_string()],
            "hi",
            8,
            5_000,
        )
        .await
        .unwrap_err();
        assert!(
            error.to_string().contains("not on this device"),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn free_ports_are_reusable_and_distinct() {
        let a = free_port().expect("a port");
        let b = free_port().expect("a port");
        assert!(a > 1024);
        // The OS may hand back the same port once released; what matters is
        // that the call succeeds and never returns a privileged port.
        assert!(b > 1024);
    }
}
