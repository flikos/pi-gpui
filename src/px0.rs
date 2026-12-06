//! px0: a code navigator that serves its interface over HTTP. The app starts
//! it for the open project and shows the page it serves in the Browser panel.
//!
//! One process per project, kept while the panel shows it and killed when the
//! panel goes away or the project changes.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use futures::channel::oneshot;

pub struct Px0 {
    child: Child,
    workspace: PathBuf,
    /// The address px0 prints once its server is up.
    ready: Option<oneshot::Receiver<Option<String>>>,
    address: Option<String>,
}

impl Px0 {
    /// Starts px0 for `workspace`. `None` when px0 is not installed or the
    /// process did not start; the address arrives on [`Self::ready`], since the
    /// server is not listening the moment the process starts.
    pub fn start(workspace: &Path) -> Option<Self> {
        let program = crate::platform::px0_program()?;
        let mut child = Command::new(program)
            .args(["-no-open", "-no-update", "-no-telemetry", "-port", "0"])
            .arg(workspace)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let (send, ready) = oneshot::channel();
        if let Some(stdout) = child.stdout.take() {
            // The line is `  url         http://127.0.0.1:59686`. The rest of
            // the output is read and dropped: a pipe nobody drains fills up and
            // stops px0 for good.
            std::thread::spawn(move || {
                let mut sender = Some(send);
                for line in BufReader::new(stdout).lines() {
                    let Ok(line) = line else { break };
                    let Some(send) = sender.take() else {
                        continue;
                    };
                    // The line is `  url         http://127.0.0.1:59686`.
                    let address = line
                        .trim()
                        .strip_prefix("url")
                        .map(str::trim)
                        .filter(|address| address.starts_with("http"))
                        .map(str::to_string);
                    if address.is_none() {
                        sender = Some(send);
                        continue;
                    }
                    send.send(address).ok();
                }
                if let Some(send) = sender {
                    send.send(None).ok();
                }
            });
        }
        Some(Self {
            child,
            workspace: workspace.to_path_buf(),
            ready: Some(ready),
            address: None,
        })
    }

    pub fn workspace(&self) -> &Path {
        &self.workspace
    }

    /// The address the server printed, once it is known.
    pub fn address(&self) -> Option<&str> {
        self.address.as_deref()
    }

    /// Takes the receiver that reports the address; it is good for one wait.
    pub fn ready(&mut self) -> Option<oneshot::Receiver<Option<String>>> {
        self.ready.take()
    }

    /// Remembers the address the receiver reported.
    pub fn set_address(&mut self, address: String) {
        self.address = Some(address);
    }
}

impl Drop for Px0 {
    fn drop(&mut self) {
        // `kill` only fails when the process is already gone, which is fine.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The page of one file inside the project, as px0 addresses it.
pub fn file_address(address: &str, workspace: &Path, file: &Path) -> String {
    let Ok(relative) = file.strip_prefix(workspace) else {
        return address.to_string();
    };
    let mut url = format!("{address}?path=");
    for &byte in relative.as_os_str().as_encoded_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'.' | b'_' | b'~' => {
                url.push(byte as char)
            }
            _ => url.push_str(&format!("%{byte:02X}")),
        }
    }
    url
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_becomes_a_path_parameter() {
        let workspace = Path::new("/p/app");
        assert_eq!(
            file_address(
                "http://127.0.0.1:7000",
                workspace,
                Path::new("/p/app/src/main.rs")
            ),
            "http://127.0.0.1:7000?path=src/main.rs"
        );
        // Spaces and non-ASCII are percent-encoded, slashes are not.
        assert_eq!(
            file_address(
                "http://127.0.0.1:7000",
                workspace,
                Path::new("/p/app/a b/док.md")
            ),
            "http://127.0.0.1:7000?path=a%20b/%D0%B4%D0%BE%D0%BA.md"
        );
        // A file outside the project opens the project itself.
        assert_eq!(
            file_address("http://127.0.0.1:7000", workspace, Path::new("/other/x.rs")),
            "http://127.0.0.1:7000"
        );
    }
}
