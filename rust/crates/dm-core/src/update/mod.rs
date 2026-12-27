//! Checks GitHub Releases for a newer version and installs it, with the C# app's contract
//! unchanged: the repository's latest release, tag `vX.Y.Z.W`, assets `DiskMonitor-Setup.exe`
//! plus `.manifest.json` and `.manifest.sig`, and the same signing key. That is what lets the C#
//! builds already installed update straight to this one.
//!
//! Trust comes from a manifest signed with a private key that only the release pipeline holds:
//! the app verifies the signature with the public key below, then checks the installer's size and
//! SHA-256 against the manifest before running it. Nothing is downloaded or installed without the
//! user's action.

pub mod crypto;
pub mod http;

use std::fmt;
use std::fs;
use std::io::Write;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::Deserialize;
use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;

use crate::time::{self, UtcTime};
use crate::win::shell::shell_execute;
use crate::win::strip_prefix_ignore_case;
use crate::{Error, PRODUCT_ID, Result, errlog, paths, strings};

const REPOSITORY_OWNER: &str = "rockenrooster";
const REPOSITORY_NAME: &str = "DiskMonitor";
const SETUP_ASSET_NAME: &str = "DiskMonitor-Setup.exe";
const MANIFEST_ASSET_NAME: &str = "DiskMonitor-Setup.exe.manifest.json";
const MANIFEST_SIGNATURE_ASSET_NAME: &str = "DiskMonitor-Setup.exe.manifest.sig";
const LATEST_RELEASE_API: &str = "https://api.github.com/repos/rockenrooster/DiskMonitor/releases/latest";
pub const REPOSITORY_URL: &str = "https://github.com/rockenrooster/DiskMonitor";
pub const RELEASES_URL: &str = "https://github.com/rockenrooster/DiskMonitor/releases";
const INSTALLER_ARGUMENTS: &str = "/VERYSILENT /SUPPRESSMSGBOXES /NORESTART /CLOSEAPPLICATIONS";
const SMALL_RESPONSE_LIMIT: usize = 4 * 1024 * 1024;

/// Public half of the release signing key. The private half exists only as a CI secret.
pub const PUBLIC_KEY_PEM: &str = "-----BEGIN PUBLIC KEY-----
MIIBojANBgkqhkiG9w0BAQEFAAOCAY8AMIIBigKCAYEAnp+PeBYK9Ul+0jXCXf6u
Li2lKsQjZI+5FTkTsIi11f1zU0euhn0gqOoNaU+XWoslKUhWBiepD1stcimPFH/W
L0/4IvSfWOI5Mzt6UTwzFEjuyZZsLgArsTgGsNU2iT2YHG19AhBJn+xYrVAMAhca
eKj+Pd0ierEQd7lKAfO+moTa6eG6qCSYZYxrR5X34SRAetXfZBPEVQwxedcPBS7i
H141i1gl3U0BfvI0R9fYSBZLzoxJRs0rBl5LppefyQ0n9d9wQowQJTx7zx993KEa
2BdG4nQi9cI7E+d+v9uLW0uZyQ7cDs/zEAZ/r55fJQSIAHOPrx7eXeJRuM9CMQ0y
mhjuGYnc1aWv9PbhcuFjzN6t5OdgBftFnSFgEFteqPfhDzbkTpusRtL5kyuWkNnF
JhQx38FQnyWbN/Azk0swvcEL+CZIUN7LuimS9UwTyJSolYs2RXppQPAofKgoakg+
zfFHBBxxdpQTeAg8HVOu/PWui8hAjz/WpYfH8rlmCOStAgMBAAE=
-----END PUBLIC KEY-----";

/// A four-part version, as release tags use (`vX.Y.Z.W`). Missing parts are 0, as the C# app
/// normalized `System.Version`.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Default)]
pub struct Version(pub [u32; 4]);

impl Version {
    /// Parses "2.0.0.4" or "v2.0.0.4" (2 to 4 parts), like `System.Version.TryParse` after the
    /// C# app stripped the "v".
    pub fn parse(text: &str) -> Option<Version> {
        let text = text.trim();
        let text = text.strip_prefix(['v', 'V']).unwrap_or(text);
        let parts: Vec<&str> = text.split('.').collect();
        if !(2..=4).contains(&parts.len()) {
            return None;
        }
        let mut version = [0u32; 4];
        for (slot, part) in version.iter_mut().zip(&parts) {
            let part = part.trim();
            if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            *slot = part.parse::<i32>().ok()? as u32;
        }
        Some(Version(version))
    }

    pub fn current() -> Version {
        Version::parse(crate::VERSION).unwrap_or_default()
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [a, b, c, d] = self.0;
        write!(f, "{a}.{b}.{c}.{d}")
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct UpdateCheckResult {
    /// The check did not get through (no network, a server error), so it says nothing about updates.
    pub failed: bool,
    pub current_version: Version,
    pub latest_version: Option<Version>,
    pub latest_version_text: String,
    pub is_update_available: bool,
    /// A newer, trusted installer exists.
    pub can_download: bool,
    /// The latest installer is trusted and not older than this build. Lets a portable copy
    /// install itself when it is already current, but never offers a downgrade.
    pub can_install: bool,
    pub release_url: Option<String>,
    pub asset_name: Option<String>,
    pub download_url: Option<String>,
    pub asset_size_bytes: i64,
    pub asset_sha256: Option<String>,
    pub message: String,
}

impl UpdateCheckResult {
    fn without_release(current_version: Version, latest_version_text: &str, message: String) -> Self {
        Self {
            failed: false,
            current_version,
            latest_version: None,
            latest_version_text: latest_version_text.to_string(),
            is_update_available: false,
            can_download: false,
            can_install: false,
            release_url: None,
            asset_name: None,
            download_url: None,
            asset_size_bytes: 0,
            asset_sha256: None,
            message,
        }
    }

    pub fn not_found(current_version: Version) -> Self {
        Self::without_release(current_version, strings::UPDATE_LATEST_NONE, strings::UPDATE_NO_RELEASE.into())
    }

    pub fn error(current_version: Version, message: String) -> Self {
        Self { failed: true, ..Self::without_release(current_version, strings::UPDATE_LATEST_UNKNOWN, message) }
    }

    /// A result for demo mode and screen renders: `latest` is offered as a verified update.
    pub fn preview(current_version: Version, latest: Version) -> Self {
        let text = format!("v{latest}");
        Self {
            failed: false,
            current_version,
            latest_version: Some(latest),
            latest_version_text: text.clone(),
            is_update_available: latest > current_version,
            can_download: latest > current_version,
            can_install: true,
            release_url: Some(format!("{RELEASES_URL}/tag/{text}")),
            asset_name: Some(SETUP_ASSET_NAME.into()),
            download_url: None,
            asset_size_bytes: 0,
            asset_sha256: None,
            message: if latest > current_version { strings::update_available(&latest.to_string()) } else { strings::UPDATE_UP_TO_DATE.into() },
        }
    }
}

/// System.Text.Json's web defaults matched property names without regard to case.
#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct UpdateManifest {
    #[serde(rename = "schemaVersion", alias = "SchemaVersion")]
    schema_version: i64,
    #[serde(alias = "Version")]
    version: String,
    #[serde(alias = "Tag")]
    tag: String,
    #[serde(rename = "assetName", alias = "AssetName")]
    asset_name: String,
    #[serde(rename = "downloadUrl", alias = "DownloadUrl")]
    download_url: String,
    #[serde(alias = "Sha256")]
    sha256: String,
    #[serde(rename = "sizeBytes", alias = "SizeBytes")]
    size_bytes: i64,
    #[serde(rename = "createdUtc", alias = "CreatedUtc")]
    created_utc: String,
}

#[derive(Debug, Deserialize)]
struct GitHubRelease {
    #[serde(default)]
    tag_name: Option<String>,
    #[serde(default)]
    html_url: Option<String>,
    #[serde(default)]
    assets: Option<Vec<GitHubAsset>>,
}

#[derive(Debug, Deserialize, Clone)]
struct GitHubAsset {
    #[serde(default)]
    name: String,
    #[serde(default)]
    browser_download_url: String,
    #[serde(default)]
    size: i64,
}

/// Where release metadata comes from. The real one is HTTPS; tests substitute fixtures.
pub trait Fetch {
    /// Status code and body of a GET.
    fn get(&self, url: &str) -> Result<(u32, Vec<u8>)>;
}

impl Fetch for http::Client {
    fn get(&self, url: &str) -> Result<(u32, Vec<u8>)> {
        self.get_bytes(url, Some("application/vnd.github+json"), SMALL_RESPONSE_LIMIT)
    }
}

fn status_error(status: u32) -> Error {
    Error::msg(format!("Response status code does not indicate success: {status}."))
}

/// One update check against the repository's latest release.
pub fn check_release(fetch: &dyn Fetch, current: Version, public_key_pem: &str) -> UpdateCheckResult {
    match check_core(fetch, current, public_key_pem) {
        Ok(result) => result,
        Err(error) => UpdateCheckResult::error(current, strings::update_error(&error.message)),
    }
}

fn check_core(fetch: &dyn Fetch, current: Version, public_key_pem: &str) -> Result<UpdateCheckResult> {
    let (status, body) = fetch.get(LATEST_RELEASE_API)?;
    if status == 404 {
        return Ok(UpdateCheckResult::not_found(current));
    }
    if !(200..300).contains(&status) {
        return Err(status_error(status));
    }
    let release: Option<GitHubRelease> = serde_json::from_slice(&body).map_err(|e| Error::msg(e.to_string()))?;
    let Some(release) = release.filter(|r| r.tag_name.as_deref().is_some_and(|t| !t.trim().is_empty())) else {
        return Ok(UpdateCheckResult::error(current, strings::update_error(strings::UPDATE_EMPTY_RESPONSE)));
    };
    let version_text = release.tag_name.as_deref().unwrap_or_default().trim().to_string();
    let Some(latest) = Version::parse(&version_text) else {
        return Ok(UpdateCheckResult::error(current, strings::update_error(&strings::update_bad_tag(&version_text))));
    };

    let assets = release.assets.unwrap_or_default();
    let select = |name: &str| assets.iter().find(|asset| asset.name.eq_ignore_ascii_case(name)).cloned();
    let asset = select(SETUP_ASSET_NAME);
    let manifest_asset = select(MANIFEST_ASSET_NAME);
    let signature_asset = select(MANIFEST_SIGNATURE_ASSET_NAME);
    let update_available = latest > current;
    let mut can_download = false;
    let mut can_install = false;
    let mut asset_sha256 = None;
    let mut download_url = asset.as_ref().map(|a| a.browser_download_url.clone());
    let mut asset_size = asset.as_ref().map_or(0, |a| a.size);
    let mut message = strings::UPDATE_UP_TO_DATE.to_string();

    if let (Some(asset), Some(manifest_asset), Some(signature_asset)) = (&asset, &manifest_asset, &signature_asset) {
        let verified = (|| -> Result<UpdateManifest> {
            let (status, manifest_bytes) = fetch.get(&manifest_asset.browser_download_url)?;
            if !(200..300).contains(&status) {
                return Err(status_error(status));
            }
            let (status, signature_bytes) = fetch.get(&signature_asset.browser_download_url)?;
            if !(200..300).contains(&status) {
                return Err(status_error(status));
            }
            if !crypto::verify_manifest_signature(&manifest_bytes, &signature_bytes, public_key_pem) {
                return Err(Error::msg("manifest signature is invalid"));
            }
            let manifest: UpdateManifest = serde_json::from_slice(&manifest_bytes).map_err(|e| Error::msg(e.to_string()))?;
            validate_manifest(&manifest, &version_text, latest, asset)?;
            Ok(manifest)
        })();
        match verified {
            Ok(manifest) => {
                asset_sha256 = Some(normalize_sha256(&manifest.sha256)?);
                download_url = Some(manifest.download_url.clone());
                asset_size = manifest.size_bytes;
                // Never offer a downgrade (a portable copy newer than the latest release).
                can_install = latest >= current;
                can_download = update_available;
                if update_available {
                    message = strings::update_available(version_text.trim_start_matches(['v', 'V']));
                }
            }
            Err(error) => {
                errlog::write("Update manifest", &error.message);
                if update_available {
                    message = strings::UPDATE_UNVERIFIED.into();
                }
            }
        }
    } else if update_available {
        message = strings::UPDATE_UNVERIFIED.into();
    }

    Ok(UpdateCheckResult {
        failed: false,
        current_version: current,
        latest_version: Some(latest),
        latest_version_text: version_text,
        is_update_available: update_available,
        can_download,
        can_install,
        release_url: release.html_url,
        asset_name: asset.map(|a| a.name),
        download_url: if can_install { download_url } else { None },
        asset_size_bytes: asset_size,
        asset_sha256,
        message,
    })
}

fn validate_manifest(manifest: &UpdateManifest, release_tag: &str, release_version: Version, setup_asset: &GitHubAsset) -> Result<()> {
    let fail = |text: &str| Err(Error::msg(text));
    if manifest.schema_version != 1 {
        return fail("manifest schema version is unsupported");
    }
    if release_tag != manifest.tag {
        return fail("manifest tag does not match release tag");
    }
    if Version::parse(&manifest.version) != Some(release_version) {
        return fail("manifest version does not match release version");
    }
    if manifest.asset_name != SETUP_ASSET_NAME {
        return fail("manifest asset name is invalid");
    }
    if manifest.size_bytes <= 0 || manifest.size_bytes != setup_asset.size {
        return fail("manifest size does not match release asset");
    }
    normalize_sha256(&manifest.sha256)?;
    if UtcTime::parse(&manifest.created_utc).is_none() {
        return fail("manifest createdUtc is invalid");
    }
    if manifest.download_url != setup_asset.browser_download_url || !is_expected_download_url(&manifest.download_url, release_tag) {
        return fail("manifest download URL is invalid");
    }
    Ok(())
}

fn is_expected_download_url(url: &str, release_tag: &str) -> bool {
    let expected = format!("/{REPOSITORY_OWNER}/{REPOSITORY_NAME}/releases/download/{release_tag}/{SETUP_ASSET_NAME}");
    let Some(rest) = url.get(..8).filter(|scheme| scheme.eq_ignore_ascii_case("https://")).map(|_| &url[8..]) else {
        return false;
    };
    let (host, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    host.eq_ignore_ascii_case("github.com") && path == expected
}

fn normalize_sha256(value: &str) -> Result<String> {
    let hash = value.trim().to_ascii_lowercase();
    if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(Error::msg("manifest SHA-256 is invalid"));
    }
    Ok(hash)
}

#[derive(Default)]
struct State {
    checking: bool,
    downloading: bool,
    download_progress: f64,
    /// A download was started in this session: the installer in the update folder is wanted.
    folder_in_use: bool,
    last_result: Option<Arc<UpdateCheckResult>>,
    last_checked: Option<UtcTime>,
}

impl State {
    /// Takes over the result of a check. One that failed by itself, without the user asking, does not
    /// make an update that was already found disappear.
    fn finish_check(&mut self, result: &Arc<UpdateCheckResult>, automatic: bool) {
        self.checking = false;
        if automatic && result.failed && self.last_result.as_ref().is_some_and(|known| known.is_update_available) {
            return;
        }
        self.last_result = Some(Arc::clone(result));
        self.last_checked = Some(time::now());
    }
}

type StatusCallback = Box<dyn Fn() + Send + Sync>;

/// Owns the update state; the UI only renders it. Checks and downloads block, so callers run
/// them off the UI thread and listen for status changes.
pub struct UpdateService {
    current_version: Version,
    state: Mutex<State>,
    /// Held while files in the update folder are written or cleaned up; never taken by the UI thread.
    folder: Mutex<()>,
    on_status_changed: Mutex<Option<StatusCallback>>,
}

impl UpdateService {
    pub fn new(current_version: Version) -> Self {
        Self { current_version, state: Mutex::new(State::default()), folder: Mutex::new(()), on_status_changed: Mutex::new(None) }
    }

    /// Called (on whichever thread made the change) when any state below changes.
    pub fn set_status_callback(&self, callback: impl Fn() + Send + Sync + 'static) {
        if let Ok(mut slot) = self.on_status_changed.lock() {
            *slot = Some(Box::new(callback));
        }
    }

    pub fn current_version(&self) -> Version {
        self.current_version
    }

    pub fn last_result(&self) -> Option<Arc<UpdateCheckResult>> {
        self.state.lock().ok().and_then(|state| state.last_result.clone())
    }

    pub fn last_checked(&self) -> Option<UtcTime> {
        self.state.lock().ok().and_then(|state| state.last_checked)
    }

    pub fn is_checking(&self) -> bool {
        self.state.lock().is_ok_and(|state| state.checking)
    }

    pub fn is_downloading(&self) -> bool {
        self.state.lock().is_ok_and(|state| state.downloading)
    }

    pub fn download_progress(&self) -> f64 {
        self.state.lock().map_or(0.0, |state| state.download_progress)
    }

    pub fn is_update_available(&self) -> bool {
        self.last_result().is_some_and(|result| result.is_update_available)
    }

    fn user_agent(&self) -> String {
        format!("{PRODUCT_ID}/{}", self.current_version)
    }

    fn notify(&self) {
        if let Ok(callback) = self.on_status_changed.lock()
            && let Some(callback) = callback.as_ref()
        {
            callback();
        }
    }

    fn update_state(&self, change: impl FnOnce(&mut State)) {
        if let Ok(mut state) = self.state.lock() {
            change(&mut state);
        }
        self.notify();
    }

    /// Sets a check result without the network, for demo mode and the screen harness.
    pub fn load_preview(&self, result: UpdateCheckResult) {
        self.update_state(|state| {
            state.last_result = Some(Arc::new(result));
            state.last_checked = Some(time::now());
        });
    }

    /// Checks GitHub for the latest release. `automatic` checks (start-up, daily) never run in a
    /// development instance: GitHub allows 60 unauthenticated requests an hour per address, and
    /// the installed copy shares them. Only one check runs at a time: a second call while one is
    /// in flight returns `None`, and the first one's result arrives as usual.
    pub fn check(&self, automatic: bool) -> Option<Arc<UpdateCheckResult>> {
        if automatic && paths::dev_instance().is_some() {
            return None;
        }
        {
            let mut state = self.state.lock().ok()?;
            if state.checking {
                return None;
            }
            state.checking = true;
        }
        self.notify();

        let result = Arc::new(match http::Client::new(&self.user_agent()) {
            Ok(client) => check_release(&client, self.current_version, PUBLIC_KEY_PEM),
            Err(error) => UpdateCheckResult::error(self.current_version, strings::update_error(&error.message)),
        });
        self.update_state(|state| state.finish_check(&result, automatic));
        Some(result)
    }

    /// Downloads the newer installer found by the last check.
    pub fn download_latest(&self) -> Result<PathBuf> {
        let result = self.last_result().ok_or_else(|| Error::msg(strings::UPDATE_CHECK_FIRST))?;
        if !result.can_download || result.download_url.is_none() {
            return Err(Error::msg(strings::UPDATE_NOTHING_TO_DOWNLOAD));
        }
        self.download_setup(&result)
    }

    /// Downloads the latest signed installer even when already current, so a portable copy can
    /// install itself.
    pub fn download_installer(&self) -> Result<PathBuf> {
        let result = match self.last_result() {
            Some(result) => result,
            None => self.check(false).or_else(|| self.last_result()).ok_or_else(|| Error::msg(strings::UPDATE_NO_INSTALLER))?,
        };
        if !result.can_install || result.download_url.is_none() {
            return Err(Error::msg(strings::UPDATE_NO_INSTALLER));
        }
        self.download_setup(&result)
    }

    fn download_setup(&self, result: &UpdateCheckResult) -> Result<PathBuf> {
        let (Some(url), Some(expected_hash)) = (result.download_url.as_deref(), result.asset_sha256.as_deref()) else {
            return Err(Error::msg(strings::UPDATE_METADATA_INCOMPLETE));
        };
        if expected_hash.trim().is_empty() || result.asset_size_bytes <= 0 {
            return Err(Error::msg(strings::UPDATE_METADATA_INCOMPLETE));
        }
        self.update_state(|state| {
            state.downloading = true;
            state.folder_in_use = true;
            state.download_progress = 0.0;
        });
        let outcome = {
            let _folder = self.folder.lock().unwrap_or_else(|e| e.into_inner());
            self.download_verified(url, expected_hash, result.asset_size_bytes as u64)
        };
        self.update_state(|state| {
            state.downloading = false;
            state.download_progress = if outcome.is_ok() { 100.0 } else { 0.0 };
        });
        outcome
    }

    fn download_verified(&self, url: &str, expected_hash: &str, expected_size: u64) -> Result<PathBuf> {
        let directory = paths::update_dir();
        fs::create_dir_all(&directory)?;
        let target = directory.join(SETUP_ASSET_NAME);
        let temporary = directory.join(format!("{SETUP_ASSET_NAME}.download"));
        let size_mismatch = || Error::msg(strings::UPDATE_SIZE_MISMATCH);

        let attempt = (|| {
            let client = http::Client::new(&self.user_agent())?;
            let mut file = fs::File::create(&temporary)?;
            let mut hasher = crypto::Sha256::new().ok_or_else(|| Error::msg("SHA-256 is unavailable."))?;
            let mut received = 0u64;
            client.get(
                url,
                None,
                &mut |head| {
                    if !(200..300).contains(&head.status) {
                        return Err(status_error(head.status));
                    }
                    // A wrong length means a wrong file; stop before downloading it.
                    if head.content_length.is_some_and(|length| length > 0 && length != expected_size) {
                        return Err(size_mismatch());
                    }
                    Ok(())
                },
                &mut |chunk| {
                    file.write_all(chunk)?;
                    hasher.update(chunk);
                    received += chunk.len() as u64;
                    if received > expected_size {
                        return Err(size_mismatch());
                    }
                    self.set_download_progress(received as f64 / expected_size as f64 * 100.0);
                    Ok(())
                },
            )?;
            file.sync_all()?;
            drop(file);
            if received != expected_size {
                return Err(size_mismatch());
            }
            let hash = hasher.finish().map(|digest| crypto::hex(&digest)).unwrap_or_default();
            if !hash.eq_ignore_ascii_case(expected_hash.trim()) {
                return Err(Error::msg(strings::UPDATE_HASH_MISMATCH));
            }
            // Only a fully verified file gets the real name.
            let _ = fs::remove_file(&target);
            fs::rename(&temporary, &target)?;
            Ok(target.clone())
        })();
        if attempt.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        attempt
    }

    fn set_download_progress(&self, progress: f64) {
        let changed = self.state.lock().is_ok_and(|mut state| {
            if (state.download_progress - progress).abs() < 1.0 {
                return false;
            }
            state.download_progress = progress;
            true
        });
        if changed {
            self.notify();
        }
    }

    /// Verifies the downloaded installer once more and runs it unattended. The installer closes
    /// this app and starts the new version when it is done.
    pub fn install_downloaded_update(&self, setup_path: &Path) -> Result<()> {
        if !setup_path.is_file() {
            return Err(Error::msg(strings::UPDATE_FILE_MISSING));
        }
        let result = self.last_result().ok_or_else(|| Error::msg(strings::UPDATE_CHECK_FIRST))?;
        let checked = open_downloaded_file(setup_path, &result)?;
        let started = shell_execute(&setup_path.to_string_lossy(), Some(INSTALLER_ARGUMENTS), None);
        drop(checked); // now that the installer runs, or did not start
        started
    }

    /// Removes the installers of earlier updates: they ran, and nothing needs them any more. Does
    /// nothing once a download was started, until the next start of the app.
    pub fn clean_folder(&self) {
        let _folder = self.folder.lock().unwrap_or_else(|e| e.into_inner());
        if !self.state.lock().is_ok_and(|state| state.folder_in_use) {
            remove_installers(&paths::update_dir());
        }
    }
}

/// Opens a downloaded installer and checks it. While the file stays open others may only read it, so
/// what was checked is what runs: no program can change or replace it in between.
fn open_downloaded_file(path: &Path, result: &UpdateCheckResult) -> Result<fs::File> {
    let Some(expected_hash) = result.asset_sha256.as_deref().filter(|hash| !hash.trim().is_empty() && result.asset_size_bytes > 0) else {
        return Err(Error::msg(strings::UPDATE_METADATA_INCOMPLETE));
    };
    let mut file = fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_READ).open(path)?;
    if file.metadata()?.len() != result.asset_size_bytes as u64 {
        return Err(Error::msg(strings::UPDATE_SIZE_MISMATCH));
    }
    let hash = crypto::hex(&crypto::sha256_file(&mut file)?);
    if !hash.eq_ignore_ascii_case(expected_hash.trim()) {
        return Err(Error::msg(strings::UPDATE_HASH_MISMATCH));
    }
    Ok(file)
}

/// Deletes the installer and the files that go with it, and nothing else.
fn remove_installers(directory: &Path) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        if entry.file_name().to_str().is_some_and(|name| strip_prefix_ignore_case(name, SETUP_ASSET_NAME).is_some()) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    const MANIFEST: &[u8] = include_bytes!("../../tests/fixtures/DiskMonitor-Setup.exe.manifest.json");
    const SIGNATURE: &[u8] = include_bytes!("../../tests/fixtures/DiskMonitor-Setup.exe.manifest.sig");
    const SETUP_URL: &str = "https://github.com/rockenrooster/DiskMonitor/releases/download/v2.0.0.4/DiskMonitor-Setup.exe";

    struct FakeServer(HashMap<String, (u32, Vec<u8>)>);

    impl Fetch for FakeServer {
        fn get(&self, url: &str) -> Result<(u32, Vec<u8>)> {
            self.0.get(url).cloned().ok_or_else(|| Error::msg("offline"))
        }
    }

    /// The v2.0.0.4 release as GitHub describes it, with the real signed manifest.
    fn release_server(manifest: &[u8], size: i64) -> FakeServer {
        let release = format!(
            r#"{{"tag_name":"v2.0.0.4","html_url":"https://github.com/rockenrooster/DiskMonitor/releases/tag/v2.0.0.4","assets":[
                {{"name":"DiskMonitor-Setup.exe","browser_download_url":"{SETUP_URL}","size":{size}}},
                {{"name":"DiskMonitor-Setup.exe.manifest.json","browser_download_url":"https://example.invalid/m.json","size":342}},
                {{"name":"DiskMonitor-Setup.exe.manifest.sig","browser_download_url":"https://example.invalid/m.sig","size":384}}]}}"#
        );
        FakeServer(HashMap::from([
            (LATEST_RELEASE_API.to_string(), (200, release.into_bytes())),
            ("https://example.invalid/m.json".to_string(), (200, manifest.to_vec())),
            ("https://example.invalid/m.sig".to_string(), (200, SIGNATURE.to_vec())),
        ]))
    }

    #[test]
    fn real_release_manifest_verifies() {
        assert!(crypto::verify_manifest_signature(MANIFEST, SIGNATURE, PUBLIC_KEY_PEM));
        let mut tampered = MANIFEST.to_vec();
        tampered[20] ^= 1;
        assert!(!crypto::verify_manifest_signature(&tampered, SIGNATURE, PUBLIC_KEY_PEM));
    }

    #[test]
    fn older_csharp_build_sees_the_update() {
        let result = check_release(&release_server(MANIFEST, 3203483), Version::parse("2.0.0.3").unwrap(), PUBLIC_KEY_PEM);
        assert!(result.is_update_available && result.can_download && result.can_install, "{}", result.message);
        assert_eq!(result.message, "Version 2.0.0.4 is available.");
        assert_eq!(result.download_url.as_deref(), Some(SETUP_URL));
        assert_eq!(result.asset_sha256.as_deref(), Some("bd3d77118fdc308391dbfbf4d91b1c8322e7f9004bf1fa68cc01f908c2f686b9"));
    }

    #[test]
    fn newer_build_is_up_to_date_and_never_downgrades() {
        let result = check_release(&release_server(MANIFEST, 3203483), Version::parse("2.1.0.0").unwrap(), PUBLIC_KEY_PEM);
        assert!(!result.is_update_available && !result.can_download && !result.can_install);
        assert_eq!(result.message, strings::UPDATE_UP_TO_DATE);
        let same = check_release(&release_server(MANIFEST, 3203483), Version::parse("2.0.0.4").unwrap(), PUBLIC_KEY_PEM);
        assert!(!same.is_update_available && same.can_install);
    }

    #[test]
    fn mismatches_are_unverified() {
        let wrong_size = check_release(&release_server(MANIFEST, 1), Version::parse("2.0.0.0").unwrap(), PUBLIC_KEY_PEM);
        assert!(wrong_size.is_update_available && !wrong_size.can_download);
        assert_eq!(wrong_size.message, strings::UPDATE_UNVERIFIED);
        let mut tampered = MANIFEST.to_vec();
        tampered[20] ^= 1;
        let bad_signature = check_release(&release_server(&tampered, 3203483), Version::parse("2.0.0.0").unwrap(), PUBLIC_KEY_PEM);
        assert!(!bad_signature.can_download);
    }

    #[test]
    fn errors_and_missing_releases() {
        let none = FakeServer(HashMap::from([(LATEST_RELEASE_API.to_string(), (404, Vec::new()))]));
        assert_eq!(check_release(&none, Version::default(), PUBLIC_KEY_PEM).message, strings::UPDATE_NO_RELEASE);
        let offline = FakeServer(HashMap::new());
        assert_eq!(check_release(&offline, Version::default(), PUBLIC_KEY_PEM).message, "Could not check for updates. offline");
        let bad_tag = FakeServer(HashMap::from([(LATEST_RELEASE_API.to_string(), (200, br#"{"tag_name":"latest"}"#.to_vec()))]));
        assert_eq!(check_release(&bad_tag, Version::default(), PUBLIC_KEY_PEM).message, "Could not check for updates. The latest release tag latest is not a version.");
    }

    fn folder(name: &str) -> PathBuf {
        let folder = paths::data_dir().join(name);
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        folder
    }

    #[test]
    fn old_installers_are_removed_and_nothing_else() {
        let folder = paths::update_dir();
        let fill = || {
            let _ = fs::remove_dir_all(&folder);
            fs::create_dir_all(&folder).unwrap();
            for name in ["DiskMonitor-Setup.exe", "diskmonitor-setup.exe.download", "DiskMonitor-Setup.exe.manifest.json", "DiskMonitor.exe", "メモ.txt"] {
                fs::write(folder.join(name), b"x").unwrap();
            }
        };
        let count = || fs::read_dir(&folder).unwrap().count();
        let service = UpdateService::new(Version::default());
        fill();
        service.clean_folder();
        assert!(count() == 2 && folder.join("DiskMonitor.exe").exists() && folder.join("メモ.txt").exists());

        fill();
        let offered = UpdateCheckResult { asset_sha256: Some("0".repeat(64)), asset_size_bytes: 1, download_url: Some("no address".into()), ..UpdateCheckResult::preview(Version::default(), Version([9, 0, 0, 0])) };
        service.load_preview(offered);
        assert!(service.download_latest().is_err());
        fill();
        service.clean_folder();
        assert_eq!(count(), 5, "a download was started: its file may be about to run");
        fs::remove_dir_all(&folder).unwrap();
        UpdateService::new(Version::default()).clean_folder(); // no folder, no problem
    }

    #[test]
    fn the_checked_installer_cannot_be_swapped() {
        use std::os::windows::process::CommandExt;
        let folder = folder("swap");
        let setup = folder.join(SETUP_ASSET_NAME);
        fs::copy(format!(r"{}\whoami.exe", crate::chkdsk::runner::system_directory()), &setup).unwrap();
        let content = fs::read(&setup).unwrap();
        let expected = |hash: String, size: usize| UpdateCheckResult { asset_sha256: Some(hash), asset_size_bytes: size as i64, ..UpdateCheckResult::preview(Version::default(), Version::default()) };
        let hash = crypto::hex(&crypto::sha256(&content).unwrap());
        assert_eq!(open_downloaded_file(&setup, &expected(hash.clone(), content.len() + 1)).unwrap_err().message, strings::UPDATE_SIZE_MISMATCH);
        assert_eq!(open_downloaded_file(&setup, &expected("0".repeat(64), content.len())).unwrap_err().message, strings::UPDATE_HASH_MISMATCH);

        let checked = open_downloaded_file(&setup, &expected(hash, content.len())).unwrap();
        let other = folder.join("other.exe");
        fs::write(&other, b"evil").unwrap();
        assert!(fs::OpenOptions::new().write(true).open(&setup).is_err());
        assert!(fs::remove_file(&setup).is_err() && fs::rename(&other, &setup).is_err() && fs::rename(&setup, folder.join("away.exe")).is_err());
        let ran = std::process::Command::new(&setup).creation_flags(0x0800_0000 /* CREATE_NO_WINDOW */).output().unwrap();
        assert!(ran.status.success(), "it can still be run");
        drop(checked);
        assert!(fs::rename(&other, &setup).is_ok());
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_failed_check_of_its_own_keeps_the_update_found_before() {
        let current = Version::parse("2.0.0.0").unwrap();
        let found = Arc::new(check_release(&release_server(MANIFEST, 3203483), current, PUBLIC_KEY_PEM));
        let failed = Arc::new(check_release(&FakeServer(HashMap::new()), current, PUBLIC_KEY_PEM));
        let none = Arc::new(check_release(&FakeServer(HashMap::from([(LATEST_RELEASE_API.to_string(), (404, Vec::new()))])), current, PUBLIC_KEY_PEM));
        assert!(!found.failed && failed.failed && !none.failed);

        let after = |checks: &[(&Arc<UpdateCheckResult>, bool)]| {
            let mut state = State { checking: true, ..Default::default() };
            for (result, automatic) in checks {
                state.finish_check(result, *automatic);
            }
            assert!(!state.checking);
            state.last_result.unwrap()
        };
        assert_eq!(after(&[(&found, true), (&failed, true)]), found);
        assert_eq!(after(&[(&found, true), (&failed, false)]), failed, "the user asked and gets the answer");
        assert_eq!(after(&[(&none, true), (&failed, true)]), failed);
        assert_eq!(after(&[(&found, true), (&none, true)]), none, "a release that was withdrawn");
    }

    #[test]
    fn versions_parse_like_system_version() {
        assert_eq!(Version::parse("v2.0.0.4"), Some(Version([2, 0, 0, 4])));
        assert_eq!(Version::parse("2.1"), Some(Version([2, 1, 0, 0])));
        assert_eq!(Version::parse("2"), None);
        assert_eq!(Version::parse("2.x"), None);
        assert!(Version::parse("2.1.0.0") > Version::parse("2.0.0.4"));
        assert!(is_expected_download_url(SETUP_URL, "v2.0.0.4"));
        assert!(!is_expected_download_url("http://github.com/rockenrooster/DiskMonitor/releases/download/v2.0.0.4/DiskMonitor-Setup.exe", "v2.0.0.4"));
    }
}
