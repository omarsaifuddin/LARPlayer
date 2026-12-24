//! Updates from the project's GitHub releases: a look for a newer one at startup, and on Windows
//! its installer downloaded, checked against the SHA-256 GitHub lists for it, and run once
//! LARPlayer has quit. Nothing is installed without a click.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, Result, bail, ensure};
use serde_json::Value;
use sha2::{Digest as _, Sha256};

const LATEST: &str = "https://api.github.com/repos/omarsaifuddin/LARPlayer/releases/latest";
/// The only places a release's page and files are taken from.
const PAGES: &str = "https://github.com/omarsaifuddin/LARPlayer/releases/";
const FILES: &str = "https://github.com/omarsaifuddin/LARPlayer/releases/download/";
/// An installer is some 16 MB.
const LARGEST: u64 = 200 << 20;

#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    pub version: String,
    /// Where to read about it, and to get it by hand.
    pub page: String,
    /// The Windows installer and its SHA-256, when this copy can run it.
    installer: Option<(String, String)>,
}

impl Release {
    /// Whether LARPlayer can put it in itself, rather than only showing its page.
    pub fn installable(&self) -> bool {
        self.installer.is_some() && install_folder().is_some()
    }
}

fn agent(limit: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(limit))
        .https_only(true)
        // GitHub refuses requests without one.
        .user_agent("LARPlayer")
        .build()
        .into()
}

/// The newest published release, if it's newer than this copy.
pub fn check() -> Result<Option<Release>> {
    match agent(Duration::from_secs(20)).get(LATEST).call() {
        Ok(mut response) => Ok(newer_release(&response.body_mut().read_json()?, env!("CARGO_PKG_VERSION"))),
        // Nothing has been published.
        Err(ureq::Error::StatusCode(404)) => Ok(None),
        Err(error) => Err(error).context("couldn't ask GitHub"),
    }
}

/// `v1.2.3` as numbers; anything else, such as a pre-release, isn't offered.
fn numbers(version: &str) -> Option<[u32; 3]> {
    let mut parts = version.strip_prefix('v').unwrap_or(version).split('.').map(str::parse);
    let found = [parts.next()?.ok()?, parts.next()?.ok()?, parts.next()?.ok()?];
    parts.next().is_none().then_some(found)
}

fn newer_release(latest: &Value, current: &str) -> Option<Release> {
    let tag = latest["tag_name"].as_str()?;
    if numbers(tag)? <= numbers(current)? {
        return None;
    }
    let version = tag.trim_start_matches('v').to_owned();
    let page = latest["html_url"].as_str().filter(|url| url.starts_with(PAGES))?.to_owned();
    let name = format!("LARPlayer-{version}-x64.msi");
    let installer = latest["assets"].as_array().and_then(|assets| {
        let asset = assets.iter().find(|asset| asset["name"] == name.as_str())?;
        let url = asset["browser_download_url"].as_str().filter(|url| url.starts_with(FILES))?;
        let sum = asset["digest"].as_str()?.strip_prefix("sha256:")?;
        (cfg!(all(windows, target_arch = "x86_64"))).then(|| (url.to_owned(), sum.to_owned()))
    });
    Some(Release { version, page, installer })
}

/// Where this copy was installed, if the installer put it there: it leaves the licence beside
/// the program.
fn install_folder() -> Option<PathBuf> {
    let folder = std::env::current_exe().ok()?.parent()?.to_owned();
    folder.join("COPYING.txt").is_file().then_some(folder)
}

/// Downloads the installer and leaves it to run when LARPlayer quits, which the caller does next.
pub fn install(release: &Release) -> Result<()> {
    let (url, sum) = release.installer.as_ref().context("there's no installer for this computer")?;
    let folder = install_folder().context("this copy wasn't put here by the installer")?;
    let downloads = dirs::data_local_dir().context("no folder to download to")?.join("LARPlayer").join("updates");
    std::fs::create_dir_all(&downloads)?;
    let installer = downloads.join(format!("LARPlayer-{}-x64.msi", release.version));
    let mut response = agent(Duration::from_secs(600)).get(url).call().context("the download failed")?;
    let bytes = response.body_mut().with_config().limit(LARGEST).read_to_vec()?;
    check_sum(&bytes, sum)?;
    std::fs::write(&installer, bytes)?;
    run_after_exit(&script(std::process::id(), &installer, &folder, &std::env::current_exe()?))
}

fn check_sum(bytes: &[u8], sum: &str) -> Result<()> {
    let found: String = Sha256::digest(bytes).iter().map(|byte| format!("{byte:02x}")).collect();
    ensure!(found.eq_ignore_ascii_case(sum), "the download doesn't match what GitHub lists");
    Ok(())
}

/// Waits for this copy to quit, installs over it (Windows asks for permission), and starts
/// LARPlayer again: the new one, or the old one if that was refused.
fn script(pid: u32, installer: &Path, folder: &Path, program: &Path) -> String {
    let quoted = |path: &Path| path.display().to_string().replace('\'', "''");
    let (installer, folder, program) = (quoted(installer), quoted(folder), quoted(program));
    format!(
        "Wait-Process -Id {pid} -ErrorAction SilentlyContinue\n\
         Start-Process msiexec.exe -Wait -ArgumentList '/i \"{installer}\" /passive INSTALLFOLDER=\"{folder}\"'\n\
         Start-Process -FilePath '{program}'"
    )
}

#[cfg(windows)]
fn run_after_exit(script: &str) -> Result<()> {
    use std::os::windows::process::CommandExt as _;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .context("couldn't start the installer")?;
    Ok(())
}

#[cfg(not(windows))]
fn run_after_exit(_: &str) -> Result<()> {
    bail!("updates are installed by hand here")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn release(tag: &str, url: &str) -> Value {
        json!({
            "tag_name": tag,
            "html_url": format!("{PAGES}tag/{tag}"),
            "assets": [{
                "name": format!("LARPlayer-{}-x64.msi", tag.trim_start_matches('v')),
                "browser_download_url": url,
                "digest": "sha256:ab",
            }],
        })
    }

    #[test]
    fn only_a_later_version_is_offered() {
        let offered = |tag| newer_release(&release(tag, "x"), "0.1.9").map(|release| release.version);
        assert_eq!(offered("v0.1.10"), Some("0.1.10".into()));
        assert_eq!(offered("v0.1.9"), None);
        assert_eq!(offered("v0.1.8"), None);
        assert_eq!(offered("v0.2.0-beta"), None);
    }

    #[test]
    fn an_installer_from_anywhere_else_is_not_run() {
        let elsewhere = newer_release(&release("v9.0.0", "https://example.com/x.msi"), "0.1.0").unwrap();
        assert_eq!(elsewhere.installer, None);
        let ours = newer_release(&release("v9.0.0", &format!("{FILES}v9.0.0/x.msi")), "0.1.0").unwrap();
        assert_eq!(ours.installer.is_some(), cfg!(all(windows, target_arch = "x86_64")));
    }

    #[test]
    fn a_changed_download_is_refused() {
        let abc = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert!(check_sum(b"abc", abc).is_ok());
        assert!(check_sum(b"abd", abc).is_err());
    }
}
