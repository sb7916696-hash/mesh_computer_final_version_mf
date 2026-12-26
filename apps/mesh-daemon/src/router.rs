//! The job router: what kind of job is this, and what must a device have to run it?
//!
//! The router decides *how* a job is handled. The scheduler still decides *which*
//! device gets it. Keeping the two apart means a new kind of job (a function, a
//! service) is added here as a route with its own runner, without touching
//! placement.
//!
//! A route that has no runner yet says so when the job is submitted. It is never
//! quietly run as something else.

use std::path::PathBuf;
use std::sync::OnceLock;

use serde_json::Value;

/// The families of work the mesh distinguishes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobKind {
    /// A finite program or script that runs once and returns its output.
    Batch,
    /// A prompt for a language model, possibly split across devices.
    Model,
    /// A job handed to Spark, Ray or Hadoop on the chosen device.
    Framework,
    /// A container run on the chosen device.
    Container,
    /// A game or desktop session watched from another device.
    Session,
    /// A stored function answering requests on demand. Not built yet.
    Function,
    /// A long-running website or API kept alive on peers. Not built yet.
    Service,
    /// A virtual machine. Not built yet.
    Machine,
}

impl JobKind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Batch => "batch",
            Self::Model => "model",
            Self::Framework => "framework",
            Self::Container => "container",
            Self::Session => "session",
            Self::Function => "function",
            Self::Service => "service",
            Self::Machine => "machine",
        }
    }

    /// Whether something can actually run this kind of job today.
    pub fn has_runner(self) -> bool {
        !matches!(self, Self::Function | Self::Service | Self::Machine)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Route {
    pub kind: JobKind,
    /// A tool the chosen device must have installed, when the job names one.
    pub needs_tool: Option<&'static str>,
}

impl Route {
    pub fn describe(&self) -> String {
        match self.needs_tool {
            Some(tool) => format!("{} (needs {tool})", self.kind.name()),
            None => self.kind.name().to_string(),
        }
    }
}

/// Tools whose presence differs from laptop to laptop and can be detected.
pub const TOOLS: &[&str] = &[
    "python",
    "node",
    "ffmpeg",
    "blender",
    "cargo",
    "docker",
    "spark-submit",
    "ray",
    "hadoop",
    "java",
    "ruby",
    "rscript",
    "deno",
    "bun",
    "go",
    "pandoc",
    "tesseract",
    "7z",
    "magick",
    "handbrakecli",
    "ollama",
];

fn known_tool(program: &str) -> Option<&'static str> {
    // "./tool" travels with the job, so no device needs it installed.
    if program.starts_with("./") {
        return None;
    }
    let file = program.rsplit(['/', '\\']).next().unwrap_or(program);
    let mut name = file.to_ascii_lowercase();
    for suffix in [".exe", ".cmd", ".bat"] {
        if let Some(stripped) = name.strip_suffix(suffix) {
            name = stripped.to_string();
            break;
        }
    }
    if name.starts_with("python") {
        name = "python".into();
    }
    TOOLS.iter().copied().find(|tool| *tool == name)
}

/// Classify one job from its workload type and payload.
pub fn route_job(workload: &str, payload: &Value) -> Route {
    let text = |key: &str| payload.get(key).and_then(Value::as_str);
    let program_tool = || {
        text("program")
            .and_then(known_tool)
            .or_else(|| text("command").and_then(|c| c.split_whitespace().next().and_then(known_tool)))
    };
    // The program comes from the owner's disk, so only the ability to show
    // that disk is needed here, not the program.
    if payload.get("guest").is_some() {
        return Route { kind: JobKind::Batch, needs_tool: Some("guest") };
    }
    let (kind, needs_tool) = match workload.to_ascii_lowercase().as_str() {
        "llm" | "distributed_llm" | "distributed-llm" | "model_serving" => (JobKind::Model, None),
        "spark" => (JobKind::Framework, Some("spark-submit")),
        "ray" => (JobKind::Framework, Some("ray")),
        "hadoop" => (JobKind::Framework, Some("hadoop")),
        "docker" | "container" => (JobKind::Container, Some("docker")),
        "stream" | "gaming" | "remote_session" | "interactive_3d" => (JobKind::Session, None),
        "function" | "faas" => (JobKind::Function, None),
        "service" | "web" | "saas" | "paas" => (JobKind::Service, None),
        "vm" | "machine" | "iaas" => (JobKind::Machine, None),
        "python" => (JobKind::Batch, Some("python")),
        _ => (JobKind::Batch, program_tool()),
    };
    Route { kind, needs_tool }
}

/// Reported by a device that is online but not taking work now, for example
/// because its battery is low. Without it, a job given to it waits for ever.
pub const RESTING: &str = "resting";

/// The runtime label a device reports for each installed tool.
pub fn tool_label(tool: &str) -> String {
    format!("tool:{tool}")
}

/// Whether a device reporting `runtimes` can take a job with this route.
///
/// A device that reports no tool labels at all runs an older build, so nothing
/// is known about it and it is not excluded.
pub fn device_has_tool(runtimes: &[String], route: &Route) -> bool {
    if runtimes.iter().any(|r| r == RESTING) {
        return false;
    }
    let Some(tool) = route.needs_tool else {
        return true;
    };
    if !runtimes.iter().any(|r| r.starts_with("tool:")) {
        // Only something that runs programs at all can be an older desktop.
        // A device that lists nothing at all is unknown, not unable.
        return runtimes.is_empty() || runtimes.iter().any(|r| r == "native");
    }
    let wanted = tool_label(tool);
    runtimes.iter().any(|r| *r == wanted)
}

fn find_tool(tool: &str) -> bool {
    let names = [format!("{tool}.exe"), format!("{tool}.cmd"), format!("{tool}.bat")];
    let on_path = std::env::var_os("PATH").is_some_and(|paths| {
        std::env::split_paths(&paths).any(|dir| {
            // The WindowsApps folder holds store stubs that open the shop
            // instead of running anything.
            let stub = dir.to_string_lossy().to_ascii_lowercase().contains("windowsapps");
            !stub && names.iter().any(|name| dir.join(name).is_file())
        })
    });
    if on_path {
        return true;
    }
    // Blender's installer does not add itself to PATH.
    tool == "blender"
        && std::env::var_os("ProgramFiles").is_some_and(|files| {
            std::fs::read_dir(PathBuf::from(files).join("Blender Foundation"))
                .into_iter()
                .flatten()
                .flatten()
                .any(|entry| entry.path().join("blender.exe").is_file())
        })
}

/// Tool labels for this device, detected once per process.
pub fn installed_tool_labels() -> &'static [String] {
    static FOUND: OnceLock<Vec<String>> = OnceLock::new();
    FOUND.get_or_init(|| {
        TOOLS
            .iter()
            .copied()
            .filter(|tool| find_tool(tool))
            // Not a tool on disk: the ability to run other laptops' programs.
            .chain(mesh_guest::available().then_some("guest"))
            // Up to 2.12, two of one laptop's jobs at a time took each other's drive.
            .chain(mesh_guest::available().then_some("guest-many"))
            .map(tool_label)
            .collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn each_kind_of_job_gets_its_own_route() {
        let script = route_job("native", &json!({"program": "C:\\Py\\python3.11.exe"}));
        assert_eq!(script, Route { kind: JobKind::Batch, needs_tool: Some("python") });
        let video = route_job("native", &json!({"command": "ffmpeg -i a.mp4 b.mkv"}));
        assert_eq!(video.needs_tool, Some("ffmpeg"));
        assert_eq!(route_job("distributed_llm", &json!({})).kind, JobKind::Model);
        assert_eq!(route_job("spark", &json!({})).needs_tool, Some("spark-submit"));
        assert_eq!(route_job("native", &json!({"program": "cmd"})).needs_tool, None);
        let guest = json!({"program": "blender.exe", "guest": {}});
        assert_eq!(route_job("native", &guest).needs_tool, Some("guest"));
    }

    #[test]
    fn routes_without_a_runner_are_marked_so() {
        for kind in ["faas", "saas", "iaas"] {
            assert!(!route_job(kind, &json!({})).kind.has_runner(), "{kind}");
        }
    }

    #[test]
    fn a_job_only_goes_to_a_device_that_has_the_tool() {
        let route = route_job("native", &json!({"program": "ffmpeg"}));
        let labels = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(device_has_tool(&labels(&["native", "tool:ffmpeg"]), &route));
        assert!(!device_has_tool(&labels(&["native", "tool:python"]), &route));
        assert!(device_has_tool(&[], &route));
        assert!(!device_has_tool(&labels(&["native", "tool:ffmpeg", RESTING]), &route));
        let any = route_job("native", &json!({"program": "cmd"}));
        assert!(!device_has_tool(&labels(&["native", RESTING]), &any));
        // An older build says nothing about tools.
        assert!(device_has_tool(&labels(&["native"]), &route));
    }
}
