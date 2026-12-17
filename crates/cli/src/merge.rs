use anyhow::{Context as _, Result, ensure};
use cli::{CliRequest, CliResponse, IpcHandshake, OpenBehavior};
use std::path::PathBuf;

pub(super) fn paths(mut paths: Vec<PathBuf>) -> Result<Option<Box<[PathBuf; 4]>>> {
    if paths.is_empty() {
        return Ok(None);
    }
    for path in &mut paths {
        ensure!(path.is_file(), "Expected a local file: {}", path.display());
        *path = std::path::absolute(&*path)?;
    }
    Ok(Some(
        paths
            .into_boxed_slice()
            .try_into()
            .ok()
            .context("Expected REMOTE LOCAL BASE MERGED")?,
    ))
}

pub(super) fn run(
    connection: IpcHandshake,
    paths: Box<[PathBuf; 4]>,
    open_behavior: OpenBehavior,
) -> Result<i32> {
    connection.requests.send(CliRequest::Merge {
        paths,
        open_behavior,
    })?;
    let mut received_reply = false;
    while let Ok(response) = connection.responses.recv() {
        received_reply = true;
        match response {
            CliResponse::Exit { status } => return Ok(status),
            CliResponse::Stderr { message } => eprintln!("{message}"),
            CliResponse::Ping => {}
            _ => anyhow::bail!("Unexpected response to --merge"),
        }
    }
    if !received_reply {
        eprintln!("The running app doesn't support --merge. Update and restart the app.");
    }
    Ok(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Args;
    use clap::Parser as _;
    use cli::ipc;

    #[test]
    fn old_app_rejects_merge_requests() -> Result<()> {
        #[derive(serde::Serialize, serde::Deserialize)]
        enum LegacyRequest {
            Open,
            SetOpenBehavior,
            DebugState,
        }
        let (requests, receiver) = ipc::channel()?;
        let receiver = receiver.to_opaque().to::<LegacyRequest>();
        let (sender, responses) = ipc::channel()?;
        drop(sender);
        let status = run(
            IpcHandshake {
                requests,
                responses,
            },
            Box::new(["remote", "local", "base", "merged"].map(PathBuf::from)),
            OpenBehavior::Default,
        )?;
        assert!(matches!(receiver.recv(), Err(ipc::IpcError::Bincode(_))));
        assert_eq!(status, 1);
        Ok(())
    }

    #[test]
    fn merge_accepts_exactly_four_local_files_in_tool_order() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let files =
            ["remote", "local", "base", "merged file"].map(|name| directory.path().join(name));
        for file in &files {
            std::fs::write(file, "content")?;
        }
        let command = Args::try_parse_from(
            ["zed", "--merge"]
                .map(PathBuf::from)
                .into_iter()
                .chain(files.clone()),
        )?;
        assert_eq!(*paths(command.merge)?.context("merge")?, files);
        assert!(Args::try_parse_from(["zed", "--merge", "a", "b", "c"]).is_err());
        assert!(Args::try_parse_from(["zed", "--merge", "a", "b", "c", "d", "extra"]).is_err());
        Ok(())
    }
}
