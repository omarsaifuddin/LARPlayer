//! Updates from the project's GitHub releases: a look for a newer one at startup, and on Windows
//! its installer downloaded and run once LARPlayer has quit. Nothing is installed without a click.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, Result, ensure};
use minisign_verify::{PublicKey, Signature};
use serde_json::Value;

const LATEST: &str = "https://api.github.com/repos/omarsaifuddin/LARPlayer/releases/latest";
/// The only places a release's page and files are taken from.
const PAGES: &str = "https://github.com/omarsaifuddin/LARPlayer/releases/";
const FILES: &str = "https://github.com/omarsaifuddin/LARPlayer/releases/download/";
/// Off for now: an update is trusted as far as GitHub and whoever can publish there. Turned on,
/// every release needs its installer's `.minisig2` uploaded beside it (and the README should
/// say how to check one).
const REQUIRE_SIGNATURE: bool = false;
/// The public half of the key releases are signed with (minisign, SLH-DSA). The secret half is
/// kept off GitHub, so whoever can publish a release still can't publish an update.
const RELEASE_KEY: &str = "U0wLzZkQZ1V3MSZn+veG0fBVmbv/y+/9hwrZ75b2MrViV4fE6PDhz3Ve";
/// An installer is some 16 MB.
const LARGEST: u64 = 200 << 20;

#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    pub version: String,
    /// Where to read about it, and to get it by hand.
    pub page: String,
    /// The Windows installer, and its signature if it has one.
    installer: Option<(String, Option<String>)>,
}

impl Release {
    /// Whether LARPlayer can put it in itself, rather than only showing its page.
    pub fn installable(&self) -> bool {
        WINDOWS && self.installer.is_some() && install_folder().is_some()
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

const WINDOWS: bool = cfg!(all(windows, target_arch = "x86_64"));

fn installer_name(version: &str) -> String {
    format!("LARPlayer-{version}-x64.msi")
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
    let asset = |name: String| {
        let asset = latest["assets"].as_array()?.iter().find(|asset| asset["name"] == name.as_str())?;
        asset["browser_download_url"].as_str().filter(|url| url.starts_with(FILES)).map(str::to_owned)
    };
    let signature = asset(format!("{}.minisig2", installer_name(&version)));
    let installer = asset(installer_name(&version))
        .filter(|_| signature.is_some() || !REQUIRE_SIGNATURE)
        .map(|url| (url, signature));
    // With no installer this copy would run, there's nothing here to offer.
    if WINDOWS && installer.is_none() {
        return None;
    }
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
    let (url, signature) = release.installer.as_ref().context("there's no installer for this computer")?;
    let folder = install_folder().context("this copy wasn't put here by the installer")?;
    let downloads = dirs::data_local_dir().context("no folder to download to")?.join("LARPlayer").join("updates");
    std::fs::create_dir_all(&downloads)?;
    let name = installer_name(&release.version);
    let installer = downloads.join(&name);
    let mut response = agent(Duration::from_secs(600)).get(url).call().context("the download failed")?;
    let bytes = response.body_mut().with_config().limit(LARGEST).read_to_vec()?;
    if REQUIRE_SIGNATURE {
        let signature = signature.as_ref().context("this release isn't signed")?;
        let mut response = agent(Duration::from_secs(60)).get(signature).call().context("the download failed")?;
        let signature = response.body_mut().with_config().limit(64 << 10).read_to_string()?;
        verify(RELEASE_KEY, &bytes, &signature, &name)?;
    }
    std::fs::write(&installer, bytes)?;
    run_after_exit(&script(std::process::id(), &installer, &folder, &std::env::current_exe()?))
}

/// That `bytes` is the file called `name` that the key's owner signed. The name is signed too,
/// so an older installer can't be passed off as a newer one.
fn verify(key: &str, bytes: &[u8], signature: &str, name: &str) -> Result<()> {
    let unsigned = "the download isn't signed with LARPlayer's release key";
    let key = PublicKey::from_base64(key).context(unsigned)?;
    let signature = Signature::decode(signature).context(unsigned)?;
    key.verify(bytes, &signature, false).context(unsigned)?;
    let named = signature.trusted_comment().split('\t').any(|field| field.strip_prefix("file:") == Some(name));
    ensure!(named, "the signature is for a different file");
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
    anyhow::bail!("updates are installed by hand here")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn release(tag: &str, files: &str) -> Value {
        let name = installer_name(tag.trim_start_matches('v'));
        let asset = |name: String| json!({ "browser_download_url": format!("{files}{name}"), "name": name });
        json!({
            "tag_name": tag,
            "html_url": format!("{PAGES}tag/{tag}"),
            "assets": [asset(name.clone()), asset(format!("{name}.minisig2"))],
        })
    }

    #[test]
    fn only_a_later_version_is_offered() {
        let offered = |tag| newer_release(&release(tag, FILES), "0.1.9").map(|release| release.version);
        assert_eq!(offered("v0.1.10"), Some("0.1.10".into()));
        assert_eq!(offered("v0.1.9"), None);
        assert_eq!(offered("v0.1.8"), None);
        assert_eq!(offered("v0.2.0-beta"), None);
    }

    #[test]
    fn an_installer_from_elsewhere_is_not_offered() {
        let found = newer_release(&release("v9.0.0", "https://example.com/"), "0.1.0");
        // Off Windows the release is still announced, with only its page to go to.
        assert_eq!(found.is_none(), WINDOWS);
        assert!(found.is_none_or(|release| release.installer.is_none()));
    }

    #[test]
    fn an_unsigned_installer_is_offered_only_while_signing_is_off() {
        let mut unsigned = release("v9.0.0", FILES);
        unsigned["assets"].as_array_mut().unwrap().pop();
        let installer = newer_release(&unsigned, "0.1.0").and_then(|release| release.installer);
        assert_eq!(installer.is_some(), !REQUIRE_SIGNATURE);
    }

    /// Made by minisign 2.0.1 with a throwaway key, over a file holding `installer bytes`.
    const SIGNATURE: &str = include_str!("../tests/fixtures/update-test.minisig2");
    const TEST_KEY: &str = "U0xS9UXtq7kJkSUTakgHp/qhvopQbwKpBGm/acYW2WCcmUS5FfWPtvwp";

    #[test]
    fn only_the_signed_file_under_its_own_name_is_run() {
        let name = installer_name("9.0.0");
        verify(TEST_KEY, b"installer bytes", SIGNATURE, &name).unwrap();
        assert!(verify(TEST_KEY, b"installer bytez", SIGNATURE, &name).is_err());
        assert!(verify(TEST_KEY, b"installer bytes", SIGNATURE, &installer_name("9.0.1")).is_err());
        // The release key reads as a key, and someone else's signature doesn't pass it.
        assert!(PublicKey::from_base64(RELEASE_KEY).is_ok());
        assert!(verify(RELEASE_KEY, b"installer bytes", SIGNATURE, &name).is_err());
    }
}
