//! Updates: this build watches upstream releases and installs nothing.
//!
//! This build is a fork of `bytesbay/pi-gpui` with its own features, so it
//! never installs an upstream release: a check compares versions, and a newer
//! upstream release shows a quiet marker in the title bar until it is marked
//! as reviewed. Nothing is downloaded, staged or swapped.
//!
//! The download-and-stage path is kept for the day this fork publishes its own
//! releases; `RELEASES` picks which of the two a check does.
//!
//! Network and file work runs in background threads through tools that are
//! always present (`curl`, plus `ditto` and `plutil` on macOS, `tar` on
//! Linux), so no HTTP stack is linked.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use futures::channel::oneshot;
use gpui::{App, AppContext as _, Context, Entity, Global, Task};
use serde_json::Value;

use crate::pi::Version;
use crate::settings::Settings;

/// Where releases come from. This fork watches upstream and installs nothing;
/// switching to `Own` takes releases from this fork's own GitHub repository,
/// which needs releases published here (tag and `script/release.sh`) and, for
/// other people to run them, a Developer ID certificate and notarization.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Releases {
    WatchUpstream,
    // Not constructed until `RELEASES` flips; the match on it keeps this path
    // and the download code live.
    #[allow(dead_code)]
    Own,
}
const RELEASES: Releases = Releases::WatchUpstream;

/// Upstream, whose code this build is a fork of.
pub const UPSTREAM_REPOSITORY: &str = "bytesbay/pi-gpui";
const OWN_REPOSITORY: &str = "flikos/pi-gpui";
/// The repository this build checks, from `RELEASES`.
const REPOSITORY: &str = match RELEASES {
    Releases::WatchUpstream => UPSTREAM_REPOSITORY,
    Releases::Own => OWN_REPOSITORY,
};
/// The upstream release this build includes. A later one is news only once it
/// is newer than this and than `upstream_reviewed`.
pub const UPSTREAM_BASE: &str = "0.2.16";
const BUNDLE_ID: &str = "dev.pi-gpui.app";
const FIRST_CHECK_DELAY: Duration = Duration::from_secs(15);
const CHECK_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);

#[derive(Clone, Debug, PartialEq)]
pub enum UpdateStatus {
    Idle,
    Checking,
    /// A newer upstream release, until the user marks it as reviewed.
    Upstream { version: Version, url: String },
    Downloading(Version),
    /// Staged next to the running app; a restart swaps them.
    Ready(Version),
    UpToDate,
    Failed(String),
}

pub struct AutoUpdater {
    status: UpdateStatus,
    current: Version,
    /// The running `.app`, `None` for development builds.
    bundle: Option<PathBuf>,
    /// The result of a check the user asked for, shown once by the hub.
    manual_result: Option<UpdateStatus>,
    manual: bool,
    /// Version before this launch, when the app was just replaced.
    updated_from: Option<String>,
    /// Plugins waiting for the result of a check (`app.checkUpdates`).
    waiters: Vec<oneshot::Sender<UpdateStatus>>,
    _poll: Task<()>,
    _check: Task<()>,
}

struct GlobalUpdater(Entity<AutoUpdater>);

impl Global for GlobalUpdater {}

impl AutoUpdater {
    pub fn init(cx: &mut App) {
        let updater = cx.new(|cx| {
            let mut this = Self {
                status: UpdateStatus::Idle,
                current: Version::app(),
                bundle: running_bundle(),
                manual_result: None,
                manual: false,
                updated_from: remember_version(),
                waiters: Vec::new(),
                _poll: Task::ready(()),
                _check: Task::ready(()),
            };
            // Watching upstream works anywhere; replacing the app needs the
            // installed bundle.
            if this.bundle.is_some() || matches!(RELEASES, Releases::WatchUpstream) {
                this._poll = cx.spawn(async move |this: gpui::WeakEntity<Self>, cx| {
                    let mut delay = FIRST_CHECK_DELAY;
                    loop {
                        cx.background_executor().timer(delay).await;
                        if this
                            .update(cx, |this: &mut Self, cx| this.check(false, cx))
                            .is_err()
                        {
                            return;
                        }
                        delay = CHECK_INTERVAL;
                    }
                });
            }
            this
        });
        cx.set_global(GlobalUpdater(updater));
    }

    pub fn global(cx: &App) -> Entity<AutoUpdater> {
        cx.global::<GlobalUpdater>().0.clone()
    }

    pub fn status(&self) -> &UpdateStatus {
        &self.status
    }

    pub fn current_version(&self) -> Version {
        self.current
    }

    /// The result of a "Check for Updates" the user asked for, once.
    pub fn take_manual_result(&mut self) -> Option<UpdateStatus> {
        self.manual_result.take()
    }

    pub fn take_updated_from(&mut self) -> Option<String> {
        self.updated_from.take()
    }

    /// A check whose result comes back through the receiver (and shows in
    /// the window like "Check for Updates…").
    pub fn check_and_wait(&mut self, cx: &mut Context<Self>) -> oneshot::Receiver<UpdateStatus> {
        let (sender, receiver) = oneshot::channel();
        self.waiters.push(sender);
        self.check(true, cx);
        receiver
    }

    /// The result of a check someone asked for: the hub shows it once and
    /// waiting plugins get it.
    fn report(&mut self, status: UpdateStatus, cx: &mut Context<Self>) {
        for waiter in self.waiters.drain(..) {
            waiter.send(status.clone()).ok();
        }
        self.manual_result = Some(status);
        cx.notify();
    }

    pub fn check(&mut self, manual: bool, cx: &mut Context<Self>) {
        if matches!(
            self.status,
            UpdateStatus::Checking | UpdateStatus::Downloading(_)
        ) {
            // The running check reports when it ends.
            self.manual |= manual;
            return;
        }
        if let UpdateStatus::Ready(_) = self.status {
            if manual {
                self.report(self.status.clone(), cx);
            }
            return;
        }
        self.manual = manual;
        self.status = UpdateStatus::Checking;
        cx.notify();

        match RELEASES {
            Releases::WatchUpstream => self.check_upstream(cx),
            Releases::Own => self.check_own(cx),
        }
    }

    /// The newest upstream release, as news only: nothing is downloaded.
    fn check_upstream(&mut self, cx: &mut Context<Self>) {
        let current = self.current;
        let reviewed = reviewed_upstream(Settings::get(cx));
        let lookup = cx.background_spawn(async move { latest_upstream(current, reviewed) });
        self._check = cx.spawn(async move |this, cx| {
            let status = match lookup.await {
                Ok(Some(release)) => UpdateStatus::Upstream {
                    version: release.version,
                    url: release.url,
                },
                Ok(None) => UpdateStatus::UpToDate,
                Err(error) => UpdateStatus::Failed(error),
            };
            this.update(cx, |this, cx| this.finish(status, cx)).ok();
        });
    }

    /// Downloads the newest release and stages it next to the running app; a
    /// restart swaps it in.
    fn check_own(&mut self, cx: &mut Context<Self>) {
        let Some(bundle) = self.bundle.clone() else {
            self.finish(
                UpdateStatus::Failed(
                    "updates work in the installed app, not in a development build".to_string(),
                ),
                cx,
            );
            return;
        };
        let current = self.current;
        let lookup = cx.background_spawn(async move { latest_own_release(current) });
        self._check = cx.spawn(async move |this, cx| {
            let release = match lookup.await {
                Ok(Some(release)) => release,
                Ok(None) => {
                    this.update(cx, |this, cx| this.finish(UpdateStatus::UpToDate, cx))
                        .ok();
                    return;
                }
                Err(error) => {
                    this.update(cx, |this, cx| this.finish(UpdateStatus::Failed(error), cx))
                        .ok();
                    return;
                }
            };
            let version = release.version;
            this.update(cx, |this, cx| {
                this.status = UpdateStatus::Downloading(version);
                cx.notify();
            })
            .ok();
            let staged = cx
                .background_spawn(async move { stage(&release, &bundle) })
                .await;
            this.update(cx, |this, cx| {
                let status = match staged {
                    Ok(()) => UpdateStatus::Ready(version),
                    Err(error) => UpdateStatus::Failed(error),
                };
                this.finish(status, cx)
            })
            .ok();
        });
    }

    fn finish(&mut self, status: UpdateStatus, cx: &mut Context<Self>) {
        if let UpdateStatus::Failed(error) = &status {
            eprintln!("pi-gpui: update check failed: {error}");
        }
        if std::mem::take(&mut self.manual) {
            self.report(status.clone(), cx);
        }
        // A failed background check is retried later; it is not shown.
        self.status = match status {
            UpdateStatus::Failed(_) | UpdateStatus::UpToDate => UpdateStatus::Idle,
            status => status,
        };
        cx.notify();
    }

    /// The user looked at the upstream release: remember it, drop the marker.
    pub fn mark_reviewed(&mut self, cx: &mut Context<Self>) {
        let version = match &self.status {
            UpdateStatus::Upstream { version, .. } => *version,
            _ => return,
        };
        crate::settings::set(cx, "upstream_reviewed", Value::String(version.to_string()));
        self.status = UpdateStatus::Idle;
        cx.notify();
    }

    /// Swaps the staged app in, relaunches it once this process has exited,
    /// and quits. The running process keeps working from the old files
    /// until it exits, as macOS allows.
    pub fn restart_to_update(&mut self, cx: &mut Context<Self>) {
        let Some(bundle) = self.bundle.clone() else {
            return;
        };
        match swap_in_staged(&bundle) {
            Ok(old) => {
                let cleanup = format!("rm -rf {}; ", shell_quote(&old));
                self.relaunch_after_exit(cleanup, cx);
            }
            Err(error) => {
                self.status = UpdateStatus::Idle;
                self.manual_result = Some(UpdateStatus::Failed(error));
                cx.notify();
            }
        }
    }

    /// Quits and starts the app again, applying a staged update if there is
    /// one. Development builds start the same binary again.
    pub fn restart(&mut self, cx: &mut Context<Self>) {
        if self.bundle.is_some() && matches!(self.status, UpdateStatus::Ready(_)) {
            self.restart_to_update(cx);
        } else {
            self.relaunch_after_exit(String::new(), cx);
        }
    }

    /// A shell waits for this process to exit, runs `cleanup`, then launches
    /// the app; this process quits.
    fn relaunch_after_exit(&mut self, cleanup: String, cx: &mut Context<Self>) {
        let launch = match &self.bundle {
            Some(bundle) if cfg!(target_os = "macos") => format!("open {}", shell_quote(bundle)),
            Some(bundle) => format!("exec {}", shell_quote(&bundle.join("bin/pi-gpui"))),
            None => match std::env::current_exe() {
                Ok(executable) => format!("exec {}", shell_quote(&executable)),
                Err(error) => {
                    self.manual_result = Some(UpdateStatus::Failed(format!(
                        "could not find the app to relaunch: {error}"
                    )));
                    cx.notify();
                    return;
                }
            },
        };
        let script = format!(
            "while kill -0 {pid} 2>/dev/null; do sleep 0.1; done; {cleanup}{launch}",
            pid = std::process::id(),
        );
        let spawned = Command::new("/bin/sh")
            .arg("-c")
            .arg(script)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
        if let Err(error) = spawned {
            self.status = UpdateStatus::Idle;
            self.manual_result = Some(UpdateStatus::Failed(format!(
                "could not relaunch: {error}; open the app again"
            )));
            cx.notify();
            return;
        }
        cx.quit();
    }
}

/// The newest upstream version this build has seen: the release it includes,
/// or a later one the user marked as reviewed.
fn reviewed_upstream(settings: &Settings) -> Option<Version> {
    Version::find_in(&settings.upstream_reviewed).max(Version::find_in(UPSTREAM_BASE))
}

struct UpstreamRelease {
    version: Version,
    /// The release's page on GitHub.
    url: String,
}

struct OwnRelease {
    version: Version,
    /// The archive for this platform.
    url: String,
}

/// The newest upstream release newer than `reviewed`.
fn latest_upstream(
    current: Version,
    reviewed: Option<Version>,
) -> Result<Option<UpstreamRelease>, String> {
    let releases = releases(current)?;
    Ok(newer_upstream(&releases, reviewed).into_iter().next())
}

/// The newest published release newer than `current` with this platform's
/// asset.
fn latest_own_release(current: Version) -> Result<Option<OwnRelease>, String> {
    let releases = releases(current)?;
    Ok(newer_own_releases(&releases, current, &asset_suffix(std::env::consts::ARCH))
        .into_iter()
        .next())
}

fn releases(current: Version) -> Result<Value, String> {
    let url = format!("https://api.github.com/repos/{REPOSITORY}/releases?per_page=30");
    serde_json::from_slice(&fetch(&url, current)?)
        .map_err(|error| format!("unexpected answer from GitHub: {error}"))
}

fn fetch(url: &str, current: Version) -> Result<Vec<u8>, String> {
    let output = Command::new("curl")
        .args(["-fsSL", "--max-time", "30"])
        .args(["-H", "Accept: application/vnd.github+json"])
        .args(["-H", &format!("User-Agent: pi-gpui/{current}")])
        .arg(url)
        .output()
        .map_err(|error| format!("could not run curl: {error}"))?;
    if output.status.success() {
        Ok(output.stdout)
    } else {
        Err(format!(
            "GitHub did not answer: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}

/// The end of this platform's release asset name: `Pi-GPUI-1.2.3-aarch64.zip`
/// on macOS, `pi-gpui-1.2.3-linux-x86_64.tar.gz` on Linux.
fn asset_suffix(arch: &str) -> String {
    if cfg!(target_os = "macos") {
        format!("-{arch}.zip")
    } else {
        format!("-linux-{arch}.tar.gz")
    }
}

/// Published releases newer than `reviewed`, newest first. `None` means no
/// version is known yet, so every published release counts.
fn newer_upstream(releases: &Value, reviewed: Option<Version>) -> Vec<UpstreamRelease> {
    let mut found: Vec<UpstreamRelease> = published(releases)
        .filter_map(|release| {
            let version = Version::find_in(release["tag_name"].as_str()?)?;
            if reviewed.is_some_and(|reviewed| version <= reviewed) {
                return None;
            }
            Some(UpstreamRelease {
                version,
                url: release["html_url"].as_str()?.to_string(),
            })
        })
        .collect();
    found.sort_by_key(|release| std::cmp::Reverse(release.version));
    found
}

/// Published releases newer than `current` with an asset ending in `suffix`,
/// newest first.
fn newer_own_releases(releases: &Value, current: Version, suffix: &str) -> Vec<OwnRelease> {
    let mut found: Vec<OwnRelease> = published(releases)
        .filter_map(|release| {
            let version = Version::find_in(release["tag_name"].as_str()?)?;
            if version <= current {
                return None;
            }
            let url = release["assets"]
                .as_array()?
                .iter()
                .find(|asset| {
                    asset["name"]
                        .as_str()
                        .is_some_and(|name| name.ends_with(suffix))
                })?
                .get("browser_download_url")?
                .as_str()?;
            Some(OwnRelease {
                version,
                url: url.to_string(),
            })
        })
        .collect();
    found.sort_by_key(|release| std::cmp::Reverse(release.version));
    found
}

/// Releases that are neither drafts nor prereleases.
fn published(releases: &Value) -> impl Iterator<Item = &Value> {
    releases
        .as_array()
        .into_iter()
        .flatten()
        .filter(|release| {
            release["draft"].as_bool() != Some(true)
                && release["prerelease"].as_bool() != Some(true)
        })
}

/// Downloads and unpacks the release, checks it, and copies it next to the
/// running app (same volume, so the restart is two renames).
fn stage(release: &OwnRelease, bundle: &Path) -> Result<(), String> {
    let cache = crate::sessions::app_cache_directory()
        .ok_or("no home directory")?
        .join("updates")
        .join(release.version.to_string());
    let _ = std::fs::remove_dir_all(&cache);
    std::fs::create_dir_all(&cache).map_err(|error| error.to_string())?;
    let archive = cache.join("update.archive");
    run(Command::new("curl")
        .args(["-fsSL", "--max-time", "900", "-o"])
        .arg(&archive)
        .arg(&release.url))?;
    let unpacked = cache.join("unpacked");
    if !cfg!(target_os = "macos") {
        return stage_linux(release, bundle, &archive, &unpacked, &cache);
    }
    run(Command::new("ditto")
        .arg("-x")
        .arg("-k")
        .arg(&archive)
        .arg(&unpacked))?;
    let app = std::fs::read_dir(&unpacked)
        .map_err(|error| error.to_string())?
        .flatten()
        .map(|entry| entry.path())
        .find(|path| path.extension().is_some_and(|extension| extension == "app"))
        .ok_or("the download has no app inside")?;

    let plist = app.join("Contents/Info.plist");
    let identifier = plist_value(&plist, "CFBundleIdentifier")?;
    let version = plist_value(&plist, "CFBundleShortVersionString")?;
    if identifier != BUNDLE_ID || Version::find_in(&version) != Some(release.version) {
        return Err(format!(
            "the download is not Pi GPUI {} ({identifier} {version})",
            release.version
        ));
    }

    let staged = staged_path(bundle)?;
    let _ = std::fs::remove_dir_all(&staged);
    run(Command::new("ditto").arg(&app).arg(&staged)).map_err(|error| {
        format!(
            "could not write next to the app in {} ({error}); move the app to a folder you can write to",
            bundle.parent().map_or_else(String::new, |parent| parent.display().to_string())
        )
    })?;
    let _ = std::fs::remove_dir_all(&cache);
    Ok(())
}

/// Linux: the tarball holds `pi-gpui.app/` (`bin/`, `share/`). The new
/// binary must report the expected version before it is staged.
fn stage_linux(
    release: &OwnRelease,
    bundle: &Path,
    archive: &Path,
    unpacked: &Path,
    cache: &Path,
) -> Result<(), String> {
    std::fs::create_dir_all(unpacked).map_err(|error| error.to_string())?;
    run(Command::new("tar")
        .arg("-xzf")
        .arg(archive)
        .arg("-C")
        .arg(unpacked))?;
    let app = unpacked.join("pi-gpui.app");
    let binary = app.join("bin/pi-gpui");
    let output = Command::new(&binary)
        .arg("--version")
        .output()
        .map_err(|error| format!("the download has no working app: {error}"))?;
    let reported = String::from_utf8_lossy(&output.stdout);
    if Version::find_in(&reported) != Some(release.version) {
        return Err(format!(
            "the download is not Pi GPUI {} ({})",
            release.version,
            reported.trim()
        ));
    }
    let staged = staged_path(bundle)?;
    let _ = std::fs::remove_dir_all(&staged);
    run(Command::new("cp").arg("-a").arg(&app).arg(&staged)).map_err(|error| {
        format!(
            "could not write next to the app in {} ({error})",
            bundle
                .parent()
                .map_or_else(String::new, |parent| parent.display().to_string())
        )
    })?;
    let _ = std::fs::remove_dir_all(cache);
    Ok(())
}

/// Moves the running app aside and the staged one into its place. Returns
/// where the old app went (removed after the relaunch).
fn swap_in_staged(bundle: &Path) -> Result<PathBuf, String> {
    let staged = staged_path(bundle)?;
    if !staged.is_dir() {
        return Err("the downloaded update is gone; it will be downloaded again".to_string());
    }
    let old = bundle.with_file_name(format!(
        ".{}.old",
        bundle
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("app")
    ));
    let _ = std::fs::remove_dir_all(&old);
    std::fs::rename(bundle, &old).map_err(|error| format!("could not replace the app: {error}"))?;
    if let Err(error) = std::fs::rename(&staged, bundle) {
        let _ = std::fs::rename(&old, bundle);
        return Err(format!("could not install the update: {error}"));
    }
    Ok(old)
}

fn staged_path(bundle: &Path) -> Result<PathBuf, String> {
    let name = bundle
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("the app has no name")?;
    Ok(bundle.with_file_name(format!(".{name}.update")))
}

fn plist_value(plist: &Path, key: &str) -> Result<String, String> {
    let output = Command::new("plutil")
        .args(["-extract", key, "raw", "-o", "-"])
        .arg(plist)
        .output()
        .map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err(format!("the download has no {key}"));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn run(command: &mut Command) -> Result<(), String> {
    let output = command.output().map_err(|error| error.to_string())?;
    if output.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).trim().to_string())
    }
}

/// `…/Pi GPUI.app` when running from a bundle; on Linux the install folder
/// from the release tarball (`…/pi-gpui.app/bin/pi-gpui`). A binary a distro
/// package put in `/usr/bin` is not one: its package manager updates it.
fn running_bundle() -> Option<PathBuf> {
    let executable = std::env::current_exe().ok()?.canonicalize().ok()?;
    if !cfg!(target_os = "macos") {
        let bin = executable.parent()?;
        let prefix = bin.parent()?;
        return (bin.file_name()? == "bin" && prefix.extension()? == "app")
            .then(|| prefix.to_path_buf());
    }
    let contents = executable.parent()?.parent()?;
    let bundle = contents.parent()?;
    (contents.file_name()? == "Contents" && bundle.extension()? == "app")
        .then(|| bundle.to_path_buf())
}

/// Stores this launch's version; returns the previous one if it differs.
fn remember_version() -> Option<String> {
    let path = crate::sessions::app_data_directory()?.join("last-version");
    let current = env!("CARGO_PKG_VERSION");
    let previous = std::fs::read_to_string(&path).ok();
    if previous.as_deref().map(str::trim) != Some(current) {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(&path, current);
    }
    previous
        .map(|previous| previous.trim().to_string())
        .filter(|previous| previous != current)
}

fn shell_quote(path: &Path) -> String {
    format!("'{}'", path.display().to_string().replace('\'', r"'\''"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn version(text: &str) -> Version {
        Version::find_in(text).unwrap()
    }

    fn releases() -> Value {
        let release = |tag: &str, prerelease: bool| {
            json!({
                "tag_name": tag,
                "draft": false,
                "prerelease": prerelease,
                "html_url": format!("https://github.com/bytesbay/pi-gpui/releases/tag/{tag}"),
                "assets": [
                    {
                        "name": format!("Pi-GPUI-{}-aarch64.zip", &tag[1..]),
                        "browser_download_url": format!("https://example.com/{tag}.zip"),
                    },
                ],
            })
        };
        json!([
            release("v0.3.0", true),
            release("v0.2.17", false),
            release("v0.2.16", false),
            release("v0.2.15", false),
        ])
    }

    fn versions(found: &[UpstreamRelease]) -> Vec<String> {
        found
            .iter()
            .map(|release| release.version.to_string())
            .collect()
    }

    #[test]
    fn only_releases_past_the_reviewed_one_are_news() {
        // Newer than the base (0.2.16) is news; the prerelease is not.
        let found = newer_upstream(&releases(), Some(version(UPSTREAM_BASE)));
        assert_eq!(versions(&found), ["0.2.17"]);
        assert_eq!(
            found[0].url,
            "https://github.com/bytesbay/pi-gpui/releases/tag/v0.2.17"
        );
        // Older than the reviewed version is not news either.
        assert_eq!(
            versions(&newer_upstream(&releases(), Some(version("0.2.14")))),
            ["0.2.17", "0.2.16", "0.2.15"]
        );
        // Equal to the reviewed version is not news.
        assert!(newer_upstream(&releases(), Some(version("0.2.17"))).is_empty());
        // Nothing reviewed yet: every published release counts.
        assert_eq!(versions(&newer_upstream(&releases(), None)).len(), 3);
    }

    #[test]
    fn own_releases_need_this_platforms_asset() {
        let found = newer_own_releases(&releases(), version("0.2.16"), "-aarch64.zip");
        assert_eq!(
            found
                .iter()
                .map(|release| release.version.to_string())
                .collect::<Vec<_>>(),
            ["0.2.17"]
        );
        assert_eq!(found[0].url, "https://example.com/v0.2.17.zip");
        assert!(newer_own_releases(&releases(), version("0.2.16"), "-x86_64.zip").is_empty());
    }
}