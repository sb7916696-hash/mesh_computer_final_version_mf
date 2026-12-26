//! The program that serves the drive, and the agent's handle to it.
//!
//! It must be a process of its own. A process that opens a file on a drive it
//! serves itself waits for its own answer in the kernel, and can then neither
//! continue nor be ended. Here the server only talks to the network, and
//! everything that opens files on the drive lives elsewhere.

use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;

use mesh_exec::pv_lite::rewrite_path_str;
use mesh_types::v2::PathMapRule;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout};

use crate::projfs::{Change, Projection};
use crate::remote::{Link, Remote};

#[derive(Debug, Serialize, Deserialize)]
struct Setup {
    root: PathBuf,
    rules: Vec<PathMapRule>,
}

#[derive(Debug, Serialize, Deserialize)]
enum Ask {
    /// A job begins: use its token, and drop copies that are out of date.
    Attach { base: String, token: String },
    /// What the program changed since the last time.
    Changes,
    /// A job ended: close its token and drop the copies it changed.
    Detach { token: String },
}

#[derive(Debug, Serialize, Deserialize)]
enum Answer {
    Done,
    Changes(Vec<Change>),
    Failed(String),
}

/// The agent's side.
pub struct Disk {
    talk: tokio::sync::Mutex<(ChildStdin, BufReader<ChildStdout>)>,
    _child: Child,
}

impl Disk {
    pub async fn start(helper: &Path, root: &Path, rules: &[PathMapRule]) -> io::Result<Self> {
        let mut child = tokio::process::Command::new(helper)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true)
            .creation_flags(0x0800_0000)
            .spawn()
            .map_err(|e| io::Error::new(e.kind(), format!("cannot start {}: {e}", helper.display())))?;
        let talk = (child.stdin.take().expect("piped"), BufReader::new(child.stdout.take().expect("piped")));
        let disk = Self { talk: talk.into(), _child: child };
        disk.exchange(&Setup { root: root.into(), rules: rules.to_vec() }).await?;
        Ok(disk)
    }

    async fn exchange(&self, message: &impl Serialize) -> io::Result<Answer> {
        let mut talk = self.talk.lock().await;
        let mut line = serde_json::to_vec(message)?;
        line.push(b'\n');
        talk.0.write_all(&line).await?;
        talk.0.flush().await?;
        let mut answer = String::new();
        if talk.1.read_line(&mut answer).await? == 0 {
            return Err(io::Error::other("the program serving the drive has stopped"));
        }
        match serde_json::from_str(&answer)? {
            Answer::Failed(why) => Err(io::Error::other(why)),
            answer => Ok(answer),
        }
    }

    pub async fn attach(&self, link: &Link) -> io::Result<()> {
        self.exchange(&Ask::Attach { base: link.base.clone(), token: link.token.clone() }).await.map(drop)
    }

    pub async fn changes(&self) -> io::Result<Vec<Change>> {
        match self.exchange(&Ask::Changes).await? {
            Answer::Changes(changes) => Ok(changes),
            _ => Ok(Vec::new()),
        }
    }

    pub async fn detach(&self, link: &Link) -> io::Result<()> {
        self.exchange(&Ask::Detach { token: link.token.clone() }).await.map(drop)
    }
}

/// The helper's side: serve until the agent closes the conversation.
pub async fn serve() -> io::Result<()> {
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut out = tokio::io::stdout();
    let mut reply = async |answer: Answer| -> io::Result<()> {
        let mut line = serde_json::to_vec(&answer)?;
        line.push(b'\n');
        out.write_all(&line).await?;
        out.flush().await
    };
    let Some(first) = lines.next_line().await? else {
        return Ok(());
    };
    let setup: Setup = serde_json::from_str(&first)?;
    let rules = setup.rules;
    let remote = Arc::new(Remote::new(setup.root.clone(), move |path| rewrite_path_str(path, &rules)));
    let projection = match Projection::start(&setup.root, remote.clone()) {
        Ok(projection) => projection,
        Err(error) => return reply(Answer::Failed(error.to_string())).await,
    };
    reply(Answer::Done).await?;
    let http = Link::client()?;
    while let Some(line) = lines.next_line().await? {
        let answer = match serde_json::from_str(&line)? {
            Ask::Attach { base, token } => {
                let link = Link::new(http.clone(), base, token);
                match remote.stale(&link).await {
                    Ok(stale) => {
                        stale.iter().for_each(|path| projection.forget(path));
                        remote.attach(link);
                        Answer::Done
                    }
                    Err(error) => Answer::Failed(error.to_string()),
                }
            }
            Ask::Changes => Answer::Changes(remote.take_changes()),
            Ask::Detach { token } => {
                // The owner has the results now; the next run fetches afresh.
                remote.take_touched().iter().for_each(|path| projection.forget(path));
                remote.detach(&token);
                Answer::Done
            }
        };
        reply(answer).await?;
    }
    Ok(())
}
