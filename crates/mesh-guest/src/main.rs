//! `mesh-guest.exe`: serves one owner's files as a drive. Started by the agent,
//! which tells it what to serve; it ends when the agent does.

#[tokio::main]
async fn main() -> std::io::Result<()> {
    mesh_guest::disk::serve().await
}
