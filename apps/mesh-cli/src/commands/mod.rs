//! Subcommands and their dispatch.

pub mod coordinator;
pub mod doctor;
pub mod llm;
pub mod logs;
pub mod run;
pub mod status;

use clap::{Args, Subcommand};
use std::path::PathBuf;

use crate::error::{CliError, EXIT_OK};

/// Flags shared by every subcommand that talks to the local agent.
#[derive(Args, Debug, Clone, Default)]
pub struct GlobalArgs {
    /// Directory holding the agent's identity.json
    /// (default: $MESH_AGENT_DATA_DIR, then ~/.mesh)
    #[arg(long, global = true, value_name = "PATH")]
    pub data_dir: Option<PathBuf>,

    /// Agent loopback control port
    /// (default: $MESH_AGENT_PORT, then 9797)
    #[arg(long, global = true, value_name = "PORT")]
    pub port: Option<u16>,
}

#[derive(Subcommand, Debug)]
pub enum Commands {
    /// Run a command through the local agent
    ///
    /// Everything after `--` is the workload argv. If `--` is omitted, the
    /// first token that is not a `mesh` flag starts the workload.
    Run(run::RunArgs),

    /// Run a prompt on the cluster's LLM tier and print the answer
    Llm(llm::LlmArgs),

    /// Show the local node, its coordinator and its current load
    Status(status::StatusArgs),

    /// List the runs this agent knows about
    Tasks,

    /// Show stdout and stderr for a task
    Logs(logs::LogsArgs),

    /// Cancel a run started through this agent
    Cancel {
        /// Task id printed by `mesh run` or `mesh tasks`
        task_id: String,
    },

    /// Ask the coordinator for a 6-digit pairing code
    Pairing(coordinator::PairingArgs),

    /// List the nodes the coordinator knows about
    Nodes(coordinator::NodesArgs),

    /// Create a new room on the coordinator (alias: create a cluster)
    CreateRoom(coordinator::CreateRoomArgs),

    /// Join a room with a pairing code
    JoinRoom(coordinator::JoinRoomArgs),

    /// Engage the panic kill switch (observe-only mode, cancel active tasks)
    Panic(status::PanicArgs),

    /// Check streaming, network and offload prerequisites (changes nothing)
    Doctor,

    /// Print the client version
    Version,
}

/// Execute one parsed command, returning the process exit code.
pub async fn dispatch(global: GlobalArgs, command: Commands) -> Result<u8, CliError> {
    match command {
        Commands::Run(args) => run::execute(&global, args).await,
        Commands::Llm(args) => llm::execute(&global, args).await,
        Commands::Status(args) => status::status(&global, args).await,
        Commands::Tasks => status::tasks(&global).await,
        Commands::Logs(args) => logs::logs(&global, args).await,
        Commands::Cancel { task_id } => status::cancel(&global, &task_id).await,
        Commands::Pairing(args) => coordinator::pairing(&global, args).await,
        Commands::Nodes(args) => coordinator::nodes(&global, args).await,
        Commands::CreateRoom(args) => coordinator::create_room(&global, args).await,
        Commands::JoinRoom(args) => coordinator::join_room(&global, args).await,
        Commands::Panic(args) => status::panic(&global, args).await,
        Commands::Doctor => doctor::execute(),
        Commands::Version => version(),
    }
}

fn version() -> Result<u8, CliError> {
    println!("mesh {}", env!("CARGO_PKG_VERSION"));
    println!("mesh-compute workspace");
    Ok(EXIT_OK)
}
